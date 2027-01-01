//! daemon RPC 方法分发与 actor 命令桥接。

use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(feature = "components")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use fluxdown_engine::download_manager::{CreateGroupSpec, GroupItemSpec};
use fluxdown_engine::log_info;
use fluxdown_protocol::method;
use fluxdown_protocol::{
    ApplicationErrorCode, CREATE_TASKS_BATCH_ID_MAX_LEN, CREATE_TASKS_MAX_ITEMS,
    CdnConfigApplyParams, CdnReportAckParams, CreateGroupRequest, CreateGroupResponse,
    CreateQueueRequest, DaemonConfigPatch, DaemonCreateTaskParams, DaemonCreateTasksParams,
    DaemonCreateTasksResult, DaemonDeleteTasksParams, DaemonTaskIdsParams, MigrationAckParams,
    RpcErrorData, RpcErrorObject, RpcRequest, RpcResponse, SelectionResolutionDto, ServiceHello,
    SiteAuthCredentialDto, SiteAuthDeleteParams, SiteAuthMatchParams, SnapshotBody,
    TaskActivityQuery, TaskSpeedHistoryQuery, ThrottleOverrideParams,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::actor::{
    ActorCallError, ActorError, ActorOperation, ActorResult, DaemonActorHandle, NewTask,
    RestartFallback, SeedLocalOptions,
};
use crate::blob_store::{BlobKind, BlobStore};
use crate::config::demo_allows;
use crate::event_hub::DaemonEventHub;
use crate::selection::DaemonSelection;

/// `daemon.task.seedLocal` 读取现成 `.torrent` 的大小上限。
#[cfg(feature = "bt")]
const SEED_LOCAL_TORRENT_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// 写出 `.torrent`。内容必须是种子；已有文件只有是空的或本身是种子才覆盖：路径由客户端给出，
/// 不能借此改写主机上的其他文件。
#[cfg(feature = "bt")]
async fn write_torrent_output(path: &std::path::Path, bytes: &[u8]) -> Result<(), RpcErrorObject> {
    let is_torrent =
        |bytes: &[u8]| fluxdown_engine::bt_local_seed::torrent_share(bytes, &[]).is_ok();
    let failed = |error: std::io::Error| invalid_argument("torrentOutput", &error.to_string());
    if !is_torrent(bytes) {
        return Err(invalid_argument(
            "torrentPath",
            "torrentPath is not a valid .torrent file",
        ));
    }
    match tokio::fs::metadata(path).await {
        Ok(existing) => {
            let replaceable = existing.is_file()
                && (existing.len() == 0
                    || (existing.len() <= SEED_LOCAL_TORRENT_MAX_BYTES
                        && is_torrent(&tokio::fs::read(path).await.map_err(failed)?)));
            if !replaceable {
                return Err(invalid_argument(
                    "torrentOutput",
                    "torrentOutput already exists and is not a .torrent file",
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(failed(error)),
    }
    tokio::fs::write(path, bytes).await.map_err(failed)
}

/// `daemon.task.seedLocal` 的生成种子参数 → 引擎选项；不合法的字段在哈希之前就报出来。
#[cfg(feature = "bt")]
fn seed_local_build_options(
    params: &fluxdown_protocol::DaemonSeedLocalParams,
) -> Result<fluxdown_engine::bt_local_seed::TorrentBuildOptions, RpcErrorObject> {
    use fluxdown_engine::bt_local_seed::{InvalidBuildOption, TorrentBuildOptions, TorrentFormat};
    let version = match params.version.trim().to_ascii_lowercase().as_str() {
        "" | "v1" => TorrentFormat::V1,
        "v2" => TorrentFormat::V2,
        "hybrid" => TorrentFormat::Hybrid,
        _ => {
            return Err(invalid_argument(
                "version",
                "version must be v1, v2 or hybrid",
            ));
        }
    };
    let options = TorrentBuildOptions {
        trackers: params.trackers.clone(),
        version,
        private: params.private,
        piece_length: (params.piece_length != 0).then_some(params.piece_length),
        web_seeds: params.web_seeds.clone(),
        comment: params.comment.clone(),
        source: params.source.clone(),
        created_by: format!("FluxDown {}", fluxdown_protocol::APP_VERSION),
    };
    options.validate().map_err(|error| {
        let field = match error {
            InvalidBuildOption::PieceLength(_) => "pieceLength",
            InvalidBuildOption::WebSeed(_) | InvalidBuildOption::TooManyWebSeeds => "webSeeds",
        };
        invalid_argument(field, &error.to_string())
    })?;
    Ok(options)
}

/// daemon 运行时共享服务。
pub struct DaemonService {
    hello: ServiceHello,
    events: DaemonEventHub,
    selections: DaemonSelection,
    db: fluxdown_engine::db::Db,
    /// daemon 数据目录：托管组件、插件，以及 Doctor 的数据目录写入探测。
    data_dir: PathBuf,
    #[cfg(feature = "plugins")]
    plugin_manager: Option<Arc<fluxdown_engine::plugin::PluginManager>>,
    /// 宿主自身外网请求的统一出口（组件下载、agent 自更新等的代理与插件改写）。
    egress: fluxdown_engine::egress::Egress,
    blobs: Arc<BlobStore>,
    #[cfg(feature = "components")]
    ffmpeg_installing: AtomicBool,
    #[cfg(feature = "components")]
    ytdlp_installing: AtomicBool,
    actor: DaemonActorHandle,
    demo_url: Option<String>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(crate) drop_folder: Option<crate::drop_folder::Controller>,
    /// BT 防吸血宿主（`daemon.bt.guard.*`）；未接线时这些方法答 `unavailable`。
    #[cfg(feature = "bt")]
    bt_guard: Option<Arc<fluxdown_engine::bt_guard::BtGuardHost>>,
    /// 社区加速的数据面；没有注入时 `daemon.community.*` 答 `unsupported`。
    community: Option<crate::community::Community>,
    /// 各连接施加的纯内存临时限速租约（连接断开时自动清除）。
    throttle_overrides: Mutex<HashMap<String, ThrottleOverrideParams>>,
    directory_checks: crate::directory_check::Checks,
}

impl DaemonService {
    #[allow(
        clippy::too_many_arguments,
        reason = "the daemon composition root passes each stateful service dependency explicitly"
    )]
    #[must_use]
    pub fn new(
        hello: ServiceHello,
        events: DaemonEventHub,
        selections: DaemonSelection,
        blobs: Arc<BlobStore>,
        actor: DaemonActorHandle,
        db: fluxdown_engine::db::Db,
        data_dir: PathBuf,
        #[cfg(feature = "plugins")] plugin_manager: Option<
            Arc<fluxdown_engine::plugin::PluginManager>,
        >,
    ) -> Self {
        let egress = fluxdown_engine::egress::Egress::new(db.clone());
        #[cfg(feature = "plugins")]
        let egress = match &plugin_manager {
            Some(manager) => egress.with_rewriter(manager.clone()),
            None => egress,
        };
        Self {
            hello,
            events,
            selections,
            blobs,
            db,
            data_dir,
            #[cfg(feature = "plugins")]
            plugin_manager,
            egress,
            #[cfg(feature = "components")]
            ffmpeg_installing: AtomicBool::new(false),
            #[cfg(feature = "components")]
            ytdlp_installing: AtomicBool::new(false),
            actor,
            demo_url: None,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            drop_folder: None,
            #[cfg(feature = "bt")]
            bt_guard: None,
            community: None,
            throttle_overrides: Mutex::new(HashMap::new()),
            directory_checks: Default::default(),
        }
    }

    #[must_use]
    pub(crate) fn with_community(mut self, community: Option<crate::community::Community>) -> Self {
        self.community = community;
        self
    }

    fn community(
        &self,
        is_local_agent: bool,
    ) -> Result<&crate::community::Community, RpcErrorObject> {
        require_local_agent(is_local_agent)?;
        self.community
            .as_ref()
            .ok_or_else(|| unsupported_error("this daemon has no community data plane"))
    }

    /// 启用演示模式：任务 / 任务组创建只放行 `demo_url`（见 [`demo_allows`]）。
    #[must_use]
    pub fn with_demo_url(mut self, demo_url: Option<String>) -> Self {
        self.demo_url = demo_url;
        self
    }

    /// 合并所有活跃连接施加的临时限速（各方向取最小正值）。
    fn merged_throttle_override(
        overrides: &HashMap<String, ThrottleOverrideParams>,
    ) -> (Option<u64>, Option<u64>) {
        let mut dl: Option<u64> = None;
        let mut ul: Option<u64> = None;
        for entry in overrides.values() {
            if let Some(v) = entry.download_limit_bytes.filter(|&v| v > 0) {
                dl = Some(dl.map_or(v, |cur| cur.min(v)));
            }
            if let Some(v) = entry.upload_limit_bytes.filter(|&v| v > 0) {
                ul = Some(ul.map_or(v, |cur| cur.min(v)));
            }
        }
        (dl, ul)
    }

    /// 连接断开时清理该连接持有的临时限速租约，避免 agent 异常退出导致 daemon 永久限速。
    pub fn clear_connection_throttle(&self, connection_id: &str) {
        let next = {
            let mut guard = self
                .throttle_overrides
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.remove(connection_id).is_none() {
                return;
            }
            Self::merged_throttle_override(&guard)
        };
        let actor = self.actor.clone();
        tokio::spawn(async move {
            if let Err(error) = actor
                .execute(ActorOperation::SetThrottleOverride {
                    download_limit_bytes: next.0,
                    upload_limit_bytes: next.1,
                })
                .await
            {
                tracing::debug!(%error, "clearing disconnected throttle override skipped");
            }
        });
    }

    /// 接入 BT 防吸血宿主（`daemon.bt.guard.*` 的数据面）。
    #[cfg(feature = "bt")]
    #[must_use]
    pub fn with_bt_guard(mut self, bt_guard: Arc<fluxdown_engine::bt_guard::BtGuardHost>) -> Self {
        self.bt_guard = Some(bt_guard);
        self
    }

    #[must_use]
    pub fn hello(&self) -> &ServiceHello {
        &self.hello
    }

    #[must_use]
    pub fn events(&self) -> &DaemonEventHub {
        &self.events
    }

    #[must_use]
    pub fn selections(&self) -> &DaemonSelection {
        &self.selections
    }

    #[must_use]
    pub fn blobs(&self) -> &Arc<BlobStore> {
        &self.blobs
    }

    /// 刷新仅在完整引擎初始化后可计算的动态投影。
    pub async fn initialize_dynamic_projection(&self) -> Result<(), RpcErrorObject> {
        #[cfg(feature = "plugins")]
        self.publish_plugins().await?;
        #[cfg(feature = "components")]
        self.publish_component_statuses().await;
        let stats = self.runtime_stats().await;
        self.events
            .publish(fluxdown_protocol::DaemonEvent::RuntimeStatsChanged(stats));
        Ok(())
    }

    /// 从线性化投影读取任务，用于二进制文件端点。
    #[must_use]
    pub fn task(&self, task_id: &str) -> Option<fluxdown_protocol::TaskDto> {
        self.events
            .inspect(|snapshot| snapshot.task(task_id).cloned())
    }

    /// Read a plugin PNG resource scoped to a live view session.
    #[must_use]
    pub fn plugin_image(&self, session: &str, id: &str) -> Option<Arc<[u8]>> {
        #[cfg(feature = "plugins")]
        {
            self.plugin_manager.as_ref()?.view_image(session, id)
        }
        #[cfg(not(feature = "plugins"))]
        {
            let _ = (session, id);
            None
        }
    }

    /// 分发 hello 后的连接级 RPC 调用。
    pub async fn call(
        &self,
        connection_id: &str,
        is_local_agent: bool,
        request: RpcRequest,
    ) -> RpcResponse {
        let id = request.id.clone();
        match self
            .call_inner(
                connection_id,
                is_local_agent,
                &request.method,
                request.params,
            )
            .await
        {
            Ok(result) => RpcResponse::success(id, result),
            Err(error) => RpcResponse::failure(id, error),
        }
    }

    pub(crate) async fn call_inner(
        &self,
        connection_id: &str,
        is_local_agent: bool,
        method_name: &str,
        params: Option<Value>,
    ) -> Result<Value, RpcErrorObject> {
        match method_name {
            method::SYSTEM_PING => Ok(json!({ "ok": true })),
            // 线上快照只带头；任务表与队列位置表经 `system.taskPage` 分页（见协议 `table_sync`）。
            method::SYSTEM_SNAPSHOT => to_value(self.events.wire_snapshot()),
            method::SYSTEM_TASK_PAGE => {
                let params = parse_params::<fluxdown_protocol::TablePageParams>(params)?;
                let page = self.events.task_page(&params).map_err(|_| {
                    invalid_argument("cursor", "cursor is not valid for this section")
                })?;
                to_value(page)
            }
            method::DAEMON_TASK_LIST => {
                let params = parse_optional_params::<fluxdown_protocol::TaskListParams>(params)?;
                to_value(
                    self.events
                        .inspect(|snapshot| list_tasks(snapshot, &params))?,
                )
            }
            method::DAEMON_TASK_GET => {
                let params = parse_params::<GetTaskParams>(params)?;
                if params.persisted {
                    let task = self
                        .db
                        .load_task_by_id(&params.task.id)
                        .await
                        .map_err(|_| internal_error("could not read saved task".to_owned()))?
                        .ok_or_else(not_found)?;
                    return to_value(fluxdown_engine_protocol::task_info_to_dto(task));
                }
                let task = self
                    .events
                    .inspect(|snapshot| snapshot.task(&params.task.id).cloned())
                    .ok_or_else(not_found)?;
                to_value(task)
            }
            method::DAEMON_TASK_ACTIVITY => {
                let query = parse_params::<TaskActivityQuery>(params)?;
                let page = self
                    .db
                    .query_task_activity(&fluxdown_engine::model::TaskActivityQuery {
                        task_id: query.task_id,
                        before_id: query.before_id,
                        after_id: query.after_id,
                        limit: query.limit,
                    })
                    .await
                    .map_err(|error| match error {
                        fluxdown_engine::error::DbError::InvalidActivityQuery(message) => {
                            invalid_argument("params", message)
                        }
                        other => internal_error(other.to_string()),
                    })?;
                to_value(fluxdown_protocol::TaskActivityPage {
                    entries: page
                        .entries
                        .into_iter()
                        .map(fluxdown_engine_protocol::task_activity_to_dto)
                        .collect(),
                    has_more: page.has_more,
                    oldest_id: page.oldest_id,
                    newest_id: page.newest_id,
                    truncated: page.truncated,
                })
            }
            method::DAEMON_TASK_SPEED_HISTORY => {
                let query = parse_params::<TaskSpeedHistoryQuery>(params)?;
                if query.task_id.is_empty() {
                    return Err(invalid_argument("taskId", "taskId is required"));
                }
                let history = self
                    .db
                    .task_speed_history(&query.task_id)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(history.map(|history| {
                    fluxdown_engine_protocol::task_speed_history_to_dto(query.task_id, history)
                }))
            }
            method::DAEMON_TASK_CREATE => self.create_task(params, false).await,
            method::DAEMON_TASK_RECORD_FLV => self.create_task(params, true).await,
            method::DAEMON_TASK_CREATE_FROM_TORRENT => {
                #[cfg(feature = "bt")]
                {
                    self.create_from_torrent(params).await
                }
                #[cfg(not(feature = "bt"))]
                {
                    Err(unsupported_error(
                        "torrent import requires BitTorrent support",
                    ))
                }
            }
            method::DAEMON_TASK_CREATE_FROM_TORRENT_URL => {
                #[cfg(feature = "bt")]
                {
                    self.create_from_torrent_url(params).await
                }
                #[cfg(not(feature = "bt"))]
                {
                    Err(unsupported_error(
                        "torrent import requires BitTorrent support",
                    ))
                }
            }
            method::DAEMON_TASK_PREFLIGHT_CREATE => self.preflight_create(params).await,
            method::DAEMON_TASK_BROWSER_START => {
                let params =
                    parse_params::<fluxdown_protocol::DaemonBrowserDownloadStartParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::BrowserDownloadStart {
                        params: Box::new(params),
                    })
                    .await
                {
                    Ok(ActorResult::Created(task_id)) => {
                        to_value(fluxdown_protocol::CreatedTask { task_id })
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_BROWSER_PROGRESS => {
                let params =
                    parse_params::<fluxdown_protocol::DaemonBrowserDownloadProgressParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::BrowserDownloadProgress { params })
                    .await
                {
                    Ok(ActorResult::Boolean(cancelled)) => {
                        to_value(fluxdown_protocol::DaemonBrowserDownloadProgressResult {
                            cancelled,
                        })
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_BROWSER_COMPLETE => {
                let params =
                    parse_params::<fluxdown_protocol::DaemonBrowserDownloadCompleteParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::BrowserDownloadComplete { params })
                    .await
                {
                    Ok(ActorResult::Task(task)) => to_value(*task),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_BROWSER_FAIL => {
                let params =
                    parse_params::<fluxdown_protocol::DaemonBrowserDownloadFailParams>(params)?;
                self.execute_unit(ActorOperation::BrowserDownloadFail { params })
                    .await
            }
            method::DAEMON_TASK_SEED_LOCAL => self.seed_local(params).await,
            method::DAEMON_TASK_BT_STATUS => {
                let params = parse_params::<fluxdown_protocol::DaemonBtStatusParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::BtStatus {
                        task_id: params.task_id,
                    })
                    .await
                {
                    Ok(ActorResult::BtStatus(status)) => to_value(*status),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_BT_PORT_STATUS => {
                match self.actor.execute(ActorOperation::BtPortStatus).await {
                    Ok(ActorResult::BtPortStatus(status)) => to_value(*status),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_REANNOUNCE => {
                let params = parse_params::<fluxdown_protocol::DaemonBtStatusParams>(params)?;
                self.execute_unit(ActorOperation::ReannounceTask {
                    task_id: params.task_id,
                })
                .await
            }
            method::DAEMON_TASK_ADD_WEB_SEED => {
                let params = parse_params::<fluxdown_protocol::AddTaskWebSeedParams>(params)?;
                self.execute_unit(ActorOperation::AddTaskWebSeed {
                    task_id: params.task_id,
                    url: params.url,
                })
                .await
            }
            method::DAEMON_TASK_BT_FILES => {
                let params = parse_params::<fluxdown_protocol::DaemonBtStatusParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::BtTaskFiles {
                        task_id: params.task_id,
                    })
                    .await
                {
                    Ok(ActorResult::BtFiles(files)) => to_value(*files),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_SET_FILE_PRIORITIES => {
                let params =
                    parse_params::<fluxdown_protocol::SetTaskFilePrioritiesParams>(params)?;
                self.execute_unit(ActorOperation::SetTaskFilePriorities {
                    task_id: params.task_id,
                    priorities: params
                        .priorities
                        .into_iter()
                        .map(|entry| (entry.index, entry.priority))
                        .collect(),
                })
                .await
            }
            method::DAEMON_TASK_RENAME_BT_FILE => {
                let params = parse_params::<fluxdown_protocol::RenameBtFileParams>(params)?;
                if params.path.trim().is_empty() {
                    return Err(invalid_argument("path", "the new path must not be empty"));
                }
                self.execute_unit(ActorOperation::RenameBtFile {
                    task_id: params.task_id,
                    index: params.index,
                    path: params.path,
                })
                .await
            }
            method::DAEMON_TASK_RECHECK => {
                let params = parse_params::<fluxdown_protocol::DaemonBtStatusParams>(params)?;
                self.execute_unit(ActorOperation::RecheckTask {
                    task_id: params.task_id,
                })
                .await
            }
            method::DAEMON_TASK_MOVE_STORAGE => {
                let params = parse_params::<fluxdown_protocol::MoveTaskStorageParams>(params)?;
                if params.save_dir.trim().is_empty() {
                    return Err(invalid_argument(
                        "saveDir",
                        "the destination folder must not be empty",
                    ));
                }
                self.execute_unit(ActorOperation::MoveTaskStorage {
                    task_id: params.task_id,
                    save_dir: params.save_dir,
                })
                .await
            }
            method::DAEMON_TASK_ED2K_STATUS => {
                let params = parse_params::<fluxdown_protocol::DaemonEd2kStatusParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::Ed2kStatus {
                        task_id: params.task_id,
                    })
                    .await
                {
                    Ok(ActorResult::Ed2kStatus(status)) => to_value(*status),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_TORRENT_SHARE => {
                let params = parse_params::<fluxdown_protocol::DaemonTorrentShareParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::TorrentShare {
                        task_id: params.task_id,
                        include_torrent: params.include_torrent,
                    })
                    .await
                {
                    Ok(ActorResult::TorrentShare(share)) => to_value(*share),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_CREATE_MANY => self.create_tasks(params).await,
            method::DAEMON_TASK_SAVE_HTML => {
                let params = parse_params::<IdParams>(params)?;
                self.demo_forbid("saving HTML responses")?;
                match self
                    .actor
                    .execute(ActorOperation::SaveHtmlResponse { task_id: params.id })
                    .await
                {
                    Ok(ActorResult::Created(task_id)) => {
                        to_value(fluxdown_protocol::CreatedTask { task_id })
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_PAUSE => {
                let params = parse_params::<IdParams>(params)?;
                self.execute_unit(ActorOperation::PauseTask { task_id: params.id })
                    .await
            }
            method::DAEMON_TASK_RESUME => {
                let params = parse_params::<IdParams>(params)?;
                self.execute_unit(ActorOperation::ResumeTask { task_id: params.id })
                    .await
            }
            method::DAEMON_TASK_RENAME => {
                let params = parse_params::<RenameParams>(params)?;
                self.execute_unit(ActorOperation::RenameTask {
                    task_id: params.task_id,
                    file_name: params.file_name,
                })
                .await
            }
            method::DAEMON_TASK_CHANGE_URL => {
                let params = parse_params::<fluxdown_protocol::ChangeTaskUrlParams>(params)?;
                self.demo_guard(&params.url)?;
                if let Some(audio_url) = &params.audio_url {
                    self.demo_guard(audio_url)?;
                }
                self.execute_unit(ActorOperation::ChangeTaskUrl {
                    task_id: params.task_id,
                    url: params.url,
                    audio_url: params.audio_url,
                })
                .await
            }
            method::DAEMON_TASK_OFFLINE_RENEWAL_TARGET => {
                require_local_agent(is_local_agent)?;
                let params = parse_params::<IdParams>(params)?;
                let target = self
                    .db
                    .offline_renewal_target(&params.id)
                    .await
                    .map_err(|error| internal_error(error.to_string()))?
                    .ok_or_else(not_found)?;
                Ok(json!(fluxdown_protocol::daemon::OfflineRenewalTarget {
                    audio_only: target.audio_only,
                    failed_audio: Some(target.failed_audio),
                    failure_revision: target.failure_revision,
                    error_message: target.error_message,
                    domain: target.domain.map(|domain| {
                        fluxdown_protocol::daemon::OfflineDeliveryDomain { id: domain.id }
                    }),
                }))
            }
            method::DAEMON_TASK_RENEW_OFFLINE => {
                require_local_agent(is_local_agent)?;
                let params =
                    parse_params::<Box<fluxdown_protocol::daemon::RenewOfflineTaskParams>>(params)?;
                if let Some(primary) = &params.primary {
                    self.demo_guard(&primary.url)?;
                }
                if let Some(audio) = &params.audio {
                    self.demo_guard(&audio.url)?;
                }
                self.execute_unit(ActorOperation::RenewOfflineTask(params))
                    .await
            }
            method::DAEMON_TASK_SET_SEGMENTS => {
                let params = parse_params::<fluxdown_protocol::SetTaskSegmentsParams>(params)?;
                if params.segments > fluxdown_protocol::MAX_TASK_SEGMENTS {
                    return Err(invalid_argument(
                        "segments",
                        &format!(
                            "segments must be at most {}",
                            fluxdown_protocol::MAX_TASK_SEGMENTS
                        ),
                    ));
                }
                self.execute_unit(ActorOperation::SetTaskSegments {
                    task_id: params.task_id,
                    segments: params.segments.max(0),
                })
                .await
            }
            method::DAEMON_TASK_SET_PROXY => {
                let params = parse_params::<fluxdown_protocol::SetTaskProxyParams>(params)?;
                self.execute_unit(ActorOperation::SetTaskProxy {
                    task_id: params.task_id,
                    proxy_url: params.proxy_url,
                })
                .await
            }
            method::DAEMON_TASK_EDIT_INFO => {
                let params = parse_params::<TaskEditInfoParams>(params)?;
                if params.browser_source_only {
                    let task = self
                        .db
                        .load_task_by_id(&params.task.id)
                        .await
                        .map_err(|_| {
                            internal_error("could not read task recreation metadata".to_owned())
                        })?
                        .ok_or_else(not_found)?;
                    let name_explicit = task.properties.name_explicit();
                    let browser_source = task.properties.browser_source.map(|source| {
                        fluxdown_protocol::daemon::BrowserSource {
                            page_url: source.page_url,
                            first_url: source.first_url,
                        }
                    });
                    return Ok(json!({
                        "browserSource": browser_source,
                        "nameExplicit": name_explicit,
                        "hlsHint": task.hls_hint && (task.origin_url.is_empty() || task.origin_url == task.url),
                        "currentHlsUrl": task.hls_hint.then_some(task.url.as_str()),
                    }));
                }
                let snapshot = fluxdown_engine::task_edit::snapshot(&self.db, &params.task.id)
                    .await
                    .map_err(internal_error)?;
                serde_json::to_value(fluxdown_engine_protocol::task_edit_snapshot_to_dto(
                    snapshot,
                ))
                .map_err(|error| internal_error(format!("{error:#}")))
            }
            method::DAEMON_TASK_EDIT => {
                let params = parse_params::<fluxdown_protocol::EditTaskParams>(params)?;
                self.execute_unit(ActorOperation::EditTask(Box::new(
                    fluxdown_engine_protocol::task_edit_to_engine(params),
                )))
                .await
            }
            method::DAEMON_TASK_DELETE => {
                let params = parse_params::<DeleteParams>(params)?;
                self.execute_unit(ActorOperation::DeleteTask {
                    task_id: params.id,
                    delete_files: params.delete_files,
                })
                .await
            }
            method::DAEMON_TASK_CLEAR_FILE => {
                let params = parse_params::<IdParams>(params)?;
                self.execute_unit(ActorOperation::ClearTaskFile { task_id: params.id })
                    .await
            }
            method::DAEMON_TASK_RESTART_FILE => {
                let params = parse_params::<RestartFileParams>(params)?;
                let fallback = match params.recreate {
                    Some(recreate) => {
                        RestartFallback::Replace(Box::new(self.new_task(*recreate, false).await?))
                    }
                    None if params.recreate_if_present => RestartFallback::DeleteOnly,
                    None => RestartFallback::Refuse,
                };
                let operation = ActorOperation::RestartMissingFile {
                    task_id: params.id,
                    fallback,
                };
                match self.actor.execute(operation).await {
                    Ok(ActorResult::Unit) => Ok(json!({ "ok": true })),
                    Ok(ActorResult::Boolean(recreate)) => Ok(json!(recreate)),
                    Ok(ActorResult::Created(task_id) | ActorResult::ExistingTask(task_id)) => {
                        Ok(json!({ "taskId": task_id }))
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_PAUSE_ALL => self.execute_unit(ActorOperation::PauseAll).await,
            method::DAEMON_TASK_RESUME_ALL => self.execute_unit(ActorOperation::ResumeAll).await,
            method::DAEMON_TASK_RESCAN => self.execute_unit(ActorOperation::RescanFiles).await,
            method::DAEMON_TASK_SET_SEED_LIMITS => {
                let params = parse_params::<SeedLimitsParams>(params)?;
                self.execute_unit(ActorOperation::SetTaskSeedLimits {
                    task_id: params.task_id,
                    ratio_limit_milli: params.ratio_limit_milli,
                    post_ratio_limit_milli: params.post_ratio_limit_milli,
                    seed_time_limit_minutes: params.seed_time_limit_minutes,
                    inactive_time_limit_minutes: params.inactive_time_limit_minutes,
                    upload_limit_bps: params.upload_limit_bps,
                })
                .await
            }
            method::DAEMON_TASK_SET_PIECE_PICKING => {
                let params = parse_params::<fluxdown_protocol::SetTaskPiecePickingParams>(params)?;
                self.execute_unit(ActorOperation::SetTaskPiecePicking {
                    task_id: params.task_id,
                    sequential: params.sequential,
                    first_last_pieces_first: params.first_last_pieces_first,
                })
                .await
            }
            method::DAEMON_TASK_SET_BT_LIMITS => {
                let params = parse_params::<fluxdown_protocol::SetTaskBtLimitsParams>(params)?;
                for (field, value) in [
                    ("downloadLimitBps", params.download_limit_bps),
                    ("uploadLimitBps", params.upload_limit_bps),
                ] {
                    if value.is_some_and(|bps| bps < 0) {
                        return Err(invalid_argument(field, "speed limits must not be negative"));
                    }
                }
                self.execute_unit(ActorOperation::SetTaskBtLimits {
                    task_id: params.task_id,
                    download_limit_bps: params.download_limit_bps,
                    upload_limit_bps: params.upload_limit_bps,
                })
                .await
            }
            method::DAEMON_TASK_SET_SUPER_SEEDING => {
                let params = parse_params::<fluxdown_protocol::SetTaskSuperSeedingParams>(params)?;
                self.execute_unit(ActorOperation::SetTaskSuperSeeding {
                    task_id: params.task_id,
                    enabled: params.enabled,
                })
                .await
            }
            method::DAEMON_TASK_VERIFY => {
                let params = parse_params::<IdParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::VerifyTask { task_id: params.id })
                    .await
                {
                    Ok(ActorResult::TaskVerify(result)) => to_value(result),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_HASH => {
                let params = parse_params::<fluxdown_protocol::DaemonTaskHashParams>(params)?;
                let algorithm = fluxdown_engine::file_hash::HashAlgorithm::parse(&params.algorithm)
                    .ok_or_else(|| {
                        invalid_argument(
                            "algorithm",
                            &format!("unsupported hash algorithm: {}", params.algorithm),
                        )
                    })?;
                match self
                    .actor
                    .execute(ActorOperation::HashTask {
                        task_id: params.task_id,
                        algorithm,
                        expected_hex: params.expected_hex,
                    })
                    .await
                {
                    Ok(ActorResult::TaskHash(result)) => to_value(result),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_TASK_PAUSE_MANY => {
                let params = parse_params::<DaemonTaskIdsParams>(params)?;
                self.execute_unit(ActorOperation::PauseTasks {
                    task_ids: params.task_ids,
                })
                .await
            }
            method::DAEMON_TASK_RESUME_MANY => {
                let params = parse_params::<DaemonTaskIdsParams>(params)?;
                self.execute_unit(ActorOperation::ResumeTasks {
                    task_ids: params.task_ids,
                })
                .await
            }
            method::DAEMON_TASK_DELETE_MANY => {
                let params = parse_params::<DaemonDeleteTasksParams>(params)?;
                self.execute_unit(ActorOperation::DeleteTasks {
                    task_ids: params.task_ids,
                    delete_files: params.delete_files,
                })
                .await
            }
            method::DAEMON_TASK_CLEAN_UNFINISHED => {
                let params = parse_params::<DaemonTaskIdsParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::CleanUnfinishedTasks {
                        task_ids: params.task_ids,
                    })
                    .await
                {
                    Ok(ActorResult::CleanedUnfinished(deleted)) => to_value(deleted),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_QUEUE_LIST => {
                to_value(self.events.inspect(|snapshot| snapshot.queues.clone()))
            }
            method::DAEMON_QUEUE_CREATE => {
                let request = parse_params::<CreateQueueRequest>(params)?;
                self.execute_unit(ActorOperation::CreateQueue {
                    name: request.name,
                    speed_limit_kbps: request.speed_limit_kbps,
                    upload_limit_kbps: request.upload_limit_kbps,
                    max_concurrent: request.max_concurrent,
                    default_save_dir: request.default_save_dir,
                    default_segments: request.default_segments,
                    default_user_agent: request.default_user_agent,
                })
                .await
            }
            method::DAEMON_QUEUE_UPDATE => {
                let params = parse_params::<UpdateQueueParams>(params)?;
                self.execute_unit(ActorOperation::UpdateQueue {
                    queue_id: params.queue_id,
                    name: params.request.name,
                    speed_limit_kbps: params.request.speed_limit_kbps,
                    upload_limit_kbps: params.request.upload_limit_kbps,
                    max_concurrent: params.request.max_concurrent,
                    default_save_dir: params.request.default_save_dir,
                    default_segments: params.request.default_segments,
                    default_user_agent: params.request.default_user_agent,
                })
                .await
            }
            method::DAEMON_QUEUE_DELETE => {
                self.queue_id_operation(params, QueueAction::Delete).await
            }
            method::DAEMON_QUEUE_START => self.queue_id_operation(params, QueueAction::Start).await,
            method::DAEMON_QUEUE_STOP => self.queue_id_operation(params, QueueAction::Stop).await,
            method::DAEMON_QUEUE_SCHEDULE => {
                let params = parse_params::<QueueScheduleParams>(params)?;
                validate_queue_schedule(&params)?;
                self.execute_unit(ActorOperation::SetQueueSchedule {
                    queue_id: params.queue_id,
                    enabled: params.enabled,
                    start_time: params.start_time,
                    stop_time: params.stop_time,
                    days: params.days,
                })
                .await
            }
            method::DAEMON_QUEUE_REORDER => {
                let params = parse_params::<QueueOrderParams>(params)?;
                self.execute_unit(ActorOperation::ReorderQueue {
                    queue_id: params.queue_id,
                    task_ids: params.task_ids,
                })
                .await
            }
            method::DAEMON_QUEUE_MOVE_TASK => {
                let params = parse_params::<MoveTaskParams>(params)?;
                self.execute_unit(ActorOperation::MoveToQueue {
                    task_id: params.task_id,
                    queue_id: params.queue_id,
                })
                .await
            }
            method::DAEMON_QUEUE_BOOST => {
                let params = parse_params::<IdParams>(params)?;
                self.execute_unit(ActorOperation::Boost { task_id: params.id })
                    .await
            }
            method::DAEMON_GROUP_LIST => {
                to_value(self.events.inspect(|snapshot| snapshot.groups.clone()))
            }
            method::DAEMON_GROUP_RESOLVE_PREVIEW => {
                let request = parse_params::<fluxdown_protocol::ResolvePreviewRequest>(params)?;
                #[cfg(feature = "plugins")]
                {
                    let source_url = request.url.clone();
                    match self
                        .actor
                        .execute(ActorOperation::ResolvePreview {
                            url: request.url,
                            cookies: request.cookies,
                            referrer: request.referrer,
                            user_agent: request.user_agent,
                            extra_headers: request.extra_headers,
                        })
                        .await
                    {
                        Ok(ActorResult::ResolvePreview(outcome)) => {
                            to_value(fluxdown_protocol::ResolvePreviewResponse {
                                name: outcome.name,
                                source_url,
                                error: outcome.error,
                                plugin_id: outcome.plugin_id,
                                items: outcome
                                    .items
                                    .into_iter()
                                    .map(manifest_item_to_preview_dto)
                                    .collect(),
                                archive_metadata: outcome
                                    .archive_metadata
                                    .map(fluxdown_engine_protocol::archive_metadata_to_dto),
                            })
                        }
                        Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                        Err(error) => Err(actor_error(error)),
                    }
                }
                #[cfg(not(feature = "plugins"))]
                {
                    let _ = request;
                    Err(unsupported_error("resolve preview requires plugins"))
                }
            }
            method::DAEMON_PLUGIN_RESOLVE_SOURCE => {
                let request = parse_params::<fluxdown_protocol::ResolvePreviewRequest>(params)?;
                #[cfg(feature = "plugins")]
                {
                    let request = fluxdown_engine::plugin::resolve_source::SourceResolveRequest {
                        url: request.url,
                        cookies: request.cookies,
                        referrer: request.referrer,
                        user_agent: request.user_agent,
                        extra_headers: request.extra_headers,
                    };
                    match self
                        .actor
                        .execute(ActorOperation::ResolveSource(request))
                        .await
                    {
                        Ok(ActorResult::ResolveSource(outcome)) => {
                            to_value(resolve_source_response(outcome))
                        }
                        Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                        Err(error) => Err(actor_error(error)),
                    }
                }
                #[cfg(not(feature = "plugins"))]
                {
                    let _ = request;
                    Err(unsupported_error("resolve source requires plugins"))
                }
            }
            method::DAEMON_GROUP_CREATE => {
                let request = parse_params::<CreateGroupRequest>(params)?;
                self.demo_guard(&request.source_url)?;
                if !request.items.is_empty() {
                    self.demo_forbid("group items")?;
                }
                let spec = self.group_spec(request);
                match self
                    .actor
                    .execute(ActorOperation::CreateGroup {
                        spec: Box::new(spec),
                    })
                    .await
                {
                    Ok(ActorResult::GroupCreated(created)) => to_value(CreateGroupResponse {
                        group_id: created.group_id().unwrap_or_default().to_owned(),
                        task_id: created.task_id().unwrap_or_default().to_owned(),
                        task_ids: created
                            .member_task_ids()
                            .iter()
                            .map(|id| id.clone().unwrap_or_default())
                            .collect(),
                    }),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_GROUP_PAUSE => self.group_id_operation(params, GroupAction::Pause).await,
            method::DAEMON_GROUP_RESUME => {
                self.group_id_operation(params, GroupAction::Resume).await
            }
            method::DAEMON_GROUP_DELETE => {
                let params = parse_params::<DeleteParams>(params)?;
                self.execute_unit(ActorOperation::DeleteGroup {
                    group_id: params.id,
                    delete_files: params.delete_files,
                })
                .await
            }
            method::DAEMON_DROP_FOLDER_STATUS
            | method::DAEMON_DROP_FOLDER_RESCAN
            | method::DAEMON_DROP_FOLDER_CONFIGURE
            | method::DAEMON_DROP_FOLDER_RETRY => {
                if method_name == method::DAEMON_DROP_FOLDER_STATUS && self.demo_url.is_some() {
                    return to_value(fluxdown_protocol::DropFolderStatus {
                        issue: "demo".into(),
                        ..Default::default()
                    });
                }
                self.demo_forbid("drop folder")?;
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                if let Some(controller) = &self.drop_folder {
                    let result = match method_name {
                        method::DAEMON_DROP_FOLDER_STATUS => {
                            controller.status(parse_optional_params(params)?).await
                        }
                        method::DAEMON_DROP_FOLDER_RESCAN => {
                            #[derive(serde::Deserialize, Default)]
                            #[serde(deny_unknown_fields)]
                            struct Empty {}
                            parse_optional_params::<Empty>(params)?;
                            controller.rescan().await
                        }
                        method::DAEMON_DROP_FOLDER_CONFIGURE => {
                            controller.configure(parse_params(params)?).await
                        }
                        _ => controller.retry(parse_params(params)?).await,
                    };
                    return to_value(result.map_err(|code| {
                        RpcErrorObject::application(
                            code,
                            RpcErrorData::new(ApplicationErrorCode::Conflict, false),
                        )
                    })?);
                }
                to_value(fluxdown_protocol::DropFolderStatus {
                    issue: "unsupported".into(),
                    ..Default::default()
                })
            }
            method::DAEMON_CONFIG_GET => {
                to_value(self.events.inspect(|snapshot| snapshot.config.clone()))
            }
            method::DAEMON_CONFIG_ARIA2_OPTIONS => {
                use fluxdown_protocol::aria2_options::{
                    Aria2OptionsRequest, Aria2OptionsResponse, export, parse,
                };
                let request = parse_params::<Aria2OptionsRequest>(params)?;
                let snapshot = self.events.inspect(|snapshot| snapshot.config.clone());
                let parsed = match request.text.as_deref() {
                    Some(text) => parse(text),
                    None => export(&snapshot.values).and_then(|text| parse(&text)),
                };
                let preview = parsed.and_then(|values| {
                    // The eventual write repeats domain validation and checks the revision.
                    crate::config::validate_config_patch(&values)
                        .map_err(|error| error.to_string())?;
                    let mut effective = snapshot.values.clone();
                    effective.extend(values.clone());
                    export(&effective).map(|text| (text, values))
                });
                let (text, values, error) = match preview {
                    Ok((text, values)) => (text, values, None),
                    Err(error) => (
                        request.text.unwrap_or_default(),
                        Default::default(),
                        Some(error),
                    ),
                };
                let defaults = export(&Default::default())
                    .map_err(|error| internal_error(error.to_string()))?;
                to_value(Aria2OptionsResponse {
                    text,
                    defaults,
                    values,
                    revision: snapshot.revision,
                    error,
                })
            }
            method::DAEMON_CONFIG_PATCH => {
                let patch = parse_params::<DaemonConfigPatch>(params)?;
                let values = crate::config::validate_config_patch(&patch.values)
                    .map_err(|error| invalid_argument("values", &error.to_string()))?;
                match self
                    .actor
                    .execute(ActorOperation::PatchConfig {
                        expected_revision: patch.expected_revision,
                        values,
                    })
                    .await
                {
                    Ok(ActorResult::Config(snapshot)) => to_value(snapshot),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_THROTTLE_SET => {
                require_local_agent(is_local_agent)?;
                let override_params = parse_params::<ThrottleOverrideParams>(params)?;
                let normalized = ThrottleOverrideParams {
                    download_limit_bytes: override_params.download_limit_bytes.filter(|&v| v > 0),
                    upload_limit_bytes: override_params.upload_limit_bytes.filter(|&v| v > 0),
                };
                let merged = {
                    let mut guard = self
                        .throttle_overrides
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if normalized.download_limit_bytes.is_none()
                        && normalized.upload_limit_bytes.is_none()
                    {
                        guard.remove(connection_id);
                    } else {
                        guard.insert(connection_id.to_owned(), normalized);
                    }
                    Self::merged_throttle_override(&guard)
                };
                self.execute_unit(ActorOperation::SetThrottleOverride {
                    download_limit_bytes: merged.0,
                    upload_limit_bytes: merged.1,
                })
                .await
            }
            method::DAEMON_CONFIG_PROXY_TEST => {
                let params = parse_params::<ProxyTestParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::TestProxy {
                        proxy_type: params.proxy_type,
                        host: params.host,
                        port: params.port,
                        username: params.username,
                        password: params.password,
                    })
                    .await
                {
                    Ok(ActorResult::ProxyLatency(latency_ms)) => {
                        to_value(json!({ "latencyMs": latency_ms }))
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_CONFIG_PROXY_ROUTE => {
                let params = parse_params::<fluxdown_protocol::ProxyRouteRequest>(params)?;
                let mut map = self
                    .db
                    .get_all_config()
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                if let Some(rules) = params.rules {
                    map.insert(
                        fluxdown_engine::proxy_config::rules::PROXY_RULES_KEY.to_owned(),
                        rules,
                    );
                }
                let url = params.url;
                let response = tokio::task::spawn_blocking(move || {
                    let raw = map
                        .get(fluxdown_engine::proxy_config::rules::PROXY_RULES_KEY)
                        .map(String::as_str)
                        .unwrap_or_default();
                    let issues = fluxdown_engine::proxy_config::rules::validate(raw);
                    let url = url.trim();
                    let explanation = (!url.is_empty()).then(|| {
                        fluxdown_engine::proxy_config::rules::explain(
                            &fluxdown_engine::proxy_config::ProxyConfig::from_config_map(&map),
                            url,
                        )
                    });
                    fluxdown_engine_protocol::proxy_route_to_dto(issues, explanation)
                })
                .await
                .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(response)
            }
            method::DAEMON_CONFIG_CONN_POLICY => {
                let raw = self
                    .db
                    .get_config("domain_conn_caps")
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?
                    .unwrap_or_default();
                let count = fluxdown_engine::segment_coordinator::count_domain_conn_policies(&raw);
                to_value(fluxdown_protocol::ConnPolicySummaryDto {
                    domain_count: u64::try_from(count).unwrap_or(u64::MAX),
                })
            }
            method::DAEMON_CONFIG_SYSTEM_PROXY => {
                let detected =
                    tokio::task::spawn_blocking(fluxdown_engine::proxy_config::detect_system_proxy)
                        .await
                        .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(match detected {
                    Ok(Some(cfg)) => fluxdown_protocol::SystemProxyDto {
                        detected: true,
                        proxy_type: cfg.proxy_type.as_str().to_owned(),
                        host: cfg.host,
                        port: cfg.port,
                        no_list: cfg.no_proxy_list,
                    },
                    Ok(None) => fluxdown_protocol::SystemProxyDto::default(),
                    Err(error) => {
                        log_info!("[daemon] system proxy detection error: {error:#}");
                        fluxdown_protocol::SystemProxyDto::default()
                    }
                })
            }
            method::DAEMON_CONFIG_CLEAR_CONN_POLICY => {
                match self.actor.execute(ActorOperation::ClearConnPolicy).await {
                    Ok(ActorResult::ConnPolicy(summary)) => to_value(summary),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_SITE_AUTH_LIST => {
                let json = self
                    .db
                    .get_config(fluxdown_engine::site_auth::SITE_AUTH_CONFIG_KEY)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?
                    .unwrap_or_default();
                to_value(crate::actor::site_auth_entries(
                    &fluxdown_engine::site_auth::parse_store(&json),
                ))
            }
            method::DAEMON_SITE_AUTH_DELETE => {
                let params = parse_params::<SiteAuthDeleteParams>(params)?;
                let site = crate::actor::normalize_site(&params.site)
                    .ok_or_else(|| invalid_argument("site", "invalid site"))?;
                self.site_auth_operation(ActorOperation::SiteAuthDelete { site })
                    .await
            }
            method::DAEMON_SITE_AUTH_GET => {
                let params = parse_params::<fluxdown_protocol::SiteAuthGetParams>(params)?;
                let site = crate::actor::normalize_site(&params.site)
                    .ok_or_else(|| invalid_argument("site", "invalid site"))?;
                let json = self
                    .db
                    .get_config(fluxdown_engine::site_auth::SITE_AUTH_CONFIG_KEY)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?
                    .unwrap_or_default();
                to_value(
                    fluxdown_engine::site_auth::parse_store(&json)
                        .remove(&site)
                        .map(|credential| SiteAuthCredentialDto {
                            site,
                            user: credential.user,
                            pass: credential.pass,
                        }),
                )
            }
            method::DAEMON_SITE_AUTH_SAVE => {
                let request = parse_params::<fluxdown_protocol::SiteAuthSaveRequest>(params)?;
                let site = crate::actor::normalize_site(&request.site)
                    .ok_or_else(|| invalid_argument("site", "invalid site"))?;
                let user = request.user.trim().to_owned();
                if user.is_empty() {
                    return Err(invalid_argument("user", "user is required"));
                }
                match self
                    .actor
                    .execute(ActorOperation::SiteAuthSave {
                        site,
                        user,
                        pass: request.pass,
                    })
                    .await
                {
                    Ok(ActorResult::SiteAuthEntry(entry)) => to_value(entry),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_SITE_AUTH_CLEAR => {
                self.site_auth_operation(ActorOperation::SiteAuthClear)
                    .await
            }
            method::DAEMON_SITE_AUTH_MATCH => {
                let params = parse_params::<SiteAuthMatchParams>(params)?;
                let json = self
                    .db
                    .get_config(fluxdown_engine::site_auth::SITE_AUTH_CONFIG_KEY)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?
                    .unwrap_or_default();
                to_value(match_site_auth(&json, &params.url))
            }
            method::AGENT_SUBSCRIPTION_FOLDERS
            | method::AGENT_SUBSCRIPTION_AUTHORIZE
            | method::AGENT_SUBSCRIPTION_REVOKE
            | method::AGENT_SUBSCRIPTION_CREDENTIAL => {
                require_local_agent(is_local_agent)?;
                self.demo_forbid("device subscriptions")?;
                let p = params.unwrap_or_default();
                let field = |key: &str| p.get(key).and_then(Value::as_str).unwrap_or_default();
                let session = field("_subscriptionSession");
                let invalid = subscription_error;
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                if method_name == method::AGENT_SUBSCRIPTION_CREDENTIAL
                    && !field("action").is_empty()
                {
                    return self
                        .db
                        .subscription_credential_action(field("_remoteSession"), &p)
                        .await
                        .map_err(invalid);
                }
                match method_name {
                    method::AGENT_SUBSCRIPTION_AUTHORIZE => to_value(
                        self.db
                            .authorize_subscription(
                                field("path").into(),
                                field("saveDir").into(),
                                session,
                            )
                            .await
                            .map_err(invalid)?,
                    ),
                    method::AGENT_SUBSCRIPTION_REVOKE => {
                        let revoked = if p.get("temporaryId").is_some() {
                            self.db
                                .discard_subscription_draft(field("temporaryId"), session)
                                .await
                        } else {
                            self.db.revoke_subscription(field("id"), session).await
                        };
                        Ok(json!({"ok": revoked.map_err(invalid)?}))
                    }
                    method::AGENT_SUBSCRIPTION_CREDENTIAL => {
                        let url = field("url");
                        let user = field("username").into();
                        let password = field("password").into();
                        #[cfg(any(target_os = "macos", target_os = "linux"))]
                        if url.to_ascii_lowercase().starts_with("sftp://") {
                            let id = self
                                .db
                                .prepare_subscription_login(url, user, password, field("sourceId"))
                                .await
                                .map_err(invalid)?;
                            return Ok(json!({"credentialRef":id}));
                        }
                        let id = self
                            .db
                            .store_subscription_login(url, user, password)
                            .await
                            .map_err(invalid)?;
                        Ok(json!({"credentialRef":id}))
                    }
                    _ => Ok(
                        json!({"folders":self.db.subscription_folders().await.map_err(invalid)?}),
                    ),
                }
            }
            method::DAEMON_RSS_CATEGORY_ROUTE => {
                require_local_agent(is_local_agent)?;
                let route = parse_params::<fluxdown_protocol::CategoryRouteDto>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::RssCategoryRoute(route))
                    .await
                {
                    Ok(ActorResult::Boolean(applied)) => to_value(applied),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_RSS_TRANSFER => {
                require_local_agent(is_local_agent)?;
                let params = params.unwrap_or_default();
                if params.get("action").and_then(Value::as_str) == Some("import") {
                    self.demo_forbid("subscription import")?;
                }
                match self
                    .actor
                    .execute(ActorOperation::RssTransfer(params))
                    .await
                {
                    Ok(ActorResult::RssTransfer(result)) => Ok(result),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_RSS_LIST_SOURCES => {
                match self.actor.execute(ActorOperation::RssListSources).await {
                    Ok(ActorResult::RssSources(sources)) => to_value(
                        sources
                            .into_iter()
                            .map(fluxdown_engine_protocol::rss_source_info_to_dto)
                            .collect::<Vec<_>>(),
                    ),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_RSS_GET_IMAGE => {
                use base64::Engine as _;
                let params = parse_params::<RssImageParams>(params)?;
                let url = self
                    .db
                    .rss_item(&params.source_id, &params.guid)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?
                    .and_then(|item| item.image_urls)
                    .and_then(|urls| urls.into_iter().nth(usize::from(params.index)))
                    .ok_or_else(|| internal_error("RSS image unavailable".to_owned()))?;
                let png = fluxdown_engine::rss::preview::load(&self.egress, &url)
                    .await
                    .map_err(|error| {
                        let message = "RSS image could not be loaded";
                        if error.is::<fluxdown_engine::rss::preview::ProxyDestinationUnverifiable>()
                        {
                            RpcErrorObject::application(
                                message,
                                RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
                                    .with_reason(
                                        fluxdown_protocol::ErrorReason::RssImageProxyUnverifiable,
                                    ),
                            )
                        } else {
                            // Clients only show a generic failure; keep the cause diagnosable.
                            fluxdown_engine::log_warn!("[rss] image preview failed: {error:#}");
                            internal_error(message.to_owned())
                        }
                    })?;
                Ok(serde_json::json!({
                    "pngBase64": base64::engine::general_purpose::STANDARD.encode(png)
                }))
            }
            method::DAEMON_RSS_GET_ITEMS => {
                let params = parse_params::<RssPageParams>(params)?;
                let items = self
                    .db
                    .load_rss_page(
                        &params.source_id,
                        fluxdown_engine::rss::MAX_ITEMS_PER_SOURCE,
                        params.offset,
                    )
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?
                    .into_iter()
                    .map(fluxdown_engine_protocol::rss_item_info_to_dto)
                    .collect::<Vec<_>>();
                to_value(items)
            }
            method::DAEMON_RSS_CREATE_SOURCE => {
                self.demo_forbid("RSS sources")?;
                let session = subscription_session(&params, is_local_agent);
                let sync_only = sync_only(&params);
                let (source, synced_position) = rss_write_params(params)?;
                check_local_headers(
                    &source.provider_id,
                    &source.proxy_url,
                    &source.cookies,
                    &source.user_agent,
                )?;
                self.db
                    .check_subscription(
                        source.provider_id.trim(),
                        source.url.trim(),
                        &source.provider_config,
                        Some(&source.save_dir),
                        &session,
                        None,
                    )
                    .await
                    .map_err(subscription_error)?;
                match self
                    .actor
                    .execute(ActorOperation::RssCreate {
                        sync_only,
                        source: Box::new(fluxdown_engine_protocol::rss_source_dto_to_engine(
                            source,
                        )),
                        synced_position,
                    })
                    .await
                {
                    Ok(ActorResult::Created(source_id)) => {
                        to_value(json!({ "sourceId": source_id }))
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_RSS_UPDATE_SOURCE => {
                self.demo_forbid("RSS sources")?;
                let session = subscription_session(&params, is_local_agent);
                let sync_only = sync_only(&params);
                let (source, synced_position) = rss_write_params(params)?;
                check_local_headers(
                    &source.provider_id,
                    &source.proxy_url,
                    &source.cookies,
                    &source.user_agent,
                )?;
                self.db
                    .check_subscription(
                        source.provider_id.trim(),
                        source.url.trim(),
                        &source.provider_config,
                        Some(&source.save_dir),
                        &session,
                        Some(&source.source_id),
                    )
                    .await
                    .map_err(subscription_error)?;
                let source_id = source.source_id.clone();
                if source_id.trim().is_empty() {
                    return Err(invalid_argument("sourceId", "sourceId is required"));
                }
                match self
                    .actor
                    .execute(ActorOperation::RssUpdate {
                        sync_only,
                        source: Box::new(fluxdown_engine_protocol::rss_source_dto_to_engine(
                            source,
                        )),
                        synced_position,
                    })
                    .await
                {
                    Ok(ActorResult::Boolean(true)) => Ok(json!({ "ok": true })),
                    Ok(ActorResult::Boolean(false)) => Err(not_found()),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_RSS_REORDER_SOURCES => {
                self.demo_forbid("RSS sources")?;
                let params = parse_params::<RssReorderParams>(params)?;
                self.execute_unit(ActorOperation::RssReorder(params.source_ids))
                    .await
            }
            method::DAEMON_RSS_DISABLE_SOURCE => {
                self.demo_forbid("RSS sources")?;
                let params = parse_params::<RssSourceIdParams>(params)?;
                self.rss_boolean_operation(ActorOperation::RssDisable(params.source_id))
                    .await
            }
            method::DAEMON_RSS_DELETE_SOURCE => {
                let sync_only = sync_only(&params);
                let params = parse_params::<RssSourceIdParams>(params)?;
                self.rss_boolean_operation(ActorOperation::RssDelete {
                    sync_only,
                    source_id: params.source_id,
                })
                .await
            }
            method::DAEMON_RSS_REFRESH_SOURCE => {
                let params = parse_params::<RssSourceIdParams>(params)?;
                self.rss_boolean_operation(ActorOperation::RssRefresh {
                    source_id: params.source_id,
                })
                .await
            }
            method::DAEMON_RSS_ITEM_ACTION => {
                let params = parse_params::<RssItemActionParams>(params)?;
                let batch = params.guids.is_some();
                let guids = match params.guids {
                    Some(ids) if params.action == "download" && params.guid.is_empty() => ids,
                    Some(_) => return Err(invalid_argument("guids", "invalid RSS batch")),
                    None => vec![params.guid],
                };
                let total = guids.len();
                if params.action != "readAll"
                    && (total == 0
                        || total > 500
                        || guids.iter().any(String::is_empty)
                        || guids.iter().collect::<std::collections::HashSet<_>>().len() != total)
                {
                    return Err(invalid_argument("guids", "invalid RSS selection"));
                }
                let operation = ActorOperation::RssItemAction {
                    source_id: params.source_id,
                    guids,
                    action: params.action,
                };
                match self.actor.execute(operation).await.map_err(actor_error)? {
                    ActorResult::Unit => Ok(json!({"ok": true})),
                    ActorResult::RssDownloads(mut done, pending) => {
                        // Do not wait on the actor: it must process the scan / torrent events.
                        for result in pending {
                            if let Ok(count) = result.await {
                                done += count;
                            }
                        }
                        if !batch && done == 0 {
                            return Err(invalid_argument("guid", "RSS download not accepted"));
                        }
                        Ok(json!({"ok": true, "done": done, "failed": total - done}))
                    }
                    _ => Err(internal_error("unexpected RSS action result".into())),
                }
            }
            method::DAEMON_RSS_VALIDATE => {
                let session = subscription_session(&params, is_local_agent);
                let filter = params
                    .as_ref()
                    .and_then(|p| p.get("filter"))
                    .map(preview_filter);
                let request = parse_params::<fluxdown_protocol::RssValidateRequest>(params)?;
                check_local_headers(
                    &request.provider_id,
                    &request.proxy_url,
                    &request.cookies,
                    &request.user_agent,
                )?;
                if request.provider_id.trim() == fluxdown_engine::subscription_local::FOLDER {
                    self.demo_forbid("device subscriptions")?;
                    let feed = self
                        .db
                        .preview_folder(
                            &request.url,
                            &request.provider_config,
                            &session,
                            request.source_id.as_deref(),
                        )
                        .await
                        .map_err(subscription_error)?;
                    let items = feed
                        .items
                        .iter()
                        .map(|it| fluxdown_engine::rss::item_from_parsed("", it, 0))
                        .collect();
                    return to_value(fluxdown_protocol::RssValidateResponse {
                        candidates: Vec::new(),
                        finding: None,
                        url: request.url,
                        feed_title: feed.title,
                        items: preview_items(items, filter),
                        error: String::new(),
                    });
                }
                match self
                    .actor
                    .execute(ActorOperation::RssValidate {
                        discovery: match (request.discover, request.discovery_page) {
                            (_, Some(page)) => fluxdown_engine::rss::Discovery::Candidate(page),
                            (true, None) => fluxdown_engine::rss::Discovery::Page,
                            (false, None) => fluxdown_engine::rss::Discovery::Off,
                        },
                        provider_id: request.provider_id,
                        provider_config: request.provider_config,
                        url: request.url,
                        cookies: request.cookies,
                        user_agent: request.user_agent,
                        proxy_url: request.proxy_url,
                    })
                    .await
                {
                    Ok(ActorResult::RssValidation(outcome)) => {
                        to_value(fluxdown_protocol::RssValidateResponse {
                            candidates: outcome
                                .candidates
                                .into_iter()
                                .map(|candidate| fluxdown_protocol::RssFeedCandidate {
                                    title: candidate.title,
                                    url: candidate.url,
                                    same_origin: candidate.same_origin,
                                })
                                .collect(),
                            finding: outcome.failure.map(preview_finding),
                            url: outcome.url,
                            feed_title: outcome.feed_title,
                            items: preview_items(outcome.items, filter),
                            error: outcome.error,
                        })
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_LINK_PROBE => {
                let request = parse_params::<fluxdown_protocol::LinkProbeParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::LinkProbe { url: request.url })
                    .await
                {
                    Ok(ActorResult::LinkProbe(result)) => to_value(result),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_RUNTIME_STATS => to_value(self.runtime_stats().await),
            method::DAEMON_FS_LIST => {
                let params = parse_optional_params::<FsListParams>(params)?;
                self.list_directories(params.path).await.and_then(to_value)
            }
            method::DAEMON_FS_DEFAULT_FILE_EXISTS => {
                let params = parse_params::<DefaultFileExistsParams>(params)?;
                let name = params.file_name.as_str();
                if name.contains(['/', '\\', ':', '\0'])
                    || !matches!(
                        std::path::Path::new(name).components().next(),
                        Some(std::path::Component::Normal(_))
                    )
                {
                    return to_value(false);
                }
                let dir = self.events.inspect(|snapshot| {
                    crate::disk_free::stats_save_dir(
                        snapshot
                            .config
                            .values
                            .get("default_save_dir")
                            .map(String::as_str),
                    )
                });
                match tokio::fs::symlink_metadata(std::path::Path::new(&dir).join(name)).await {
                    Ok(metadata) => to_value(metadata.is_file()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => to_value(false),
                    Err(error) => Err(internal_error(format!(
                        "check default download file: {error:#}"
                    ))),
                }
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_LIST => to_value(self.list_plugins().await?),
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_SNIFF_RULES => {
                let manager = self.plugin_manager()?;
                let plugins = manager.list().await;
                let result = fluxdown_engine::plugin::sniff_pack::query(&plugins, &self.db)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(fluxdown_protocol::PluginSniffRulesDto {
                    sequence: result.sequence,
                    epoch: result.epoch,
                    pack: result.pack,
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_PAGE_SCRIPTS => {
                let manager = self.plugin_manager()?;
                let plugins = manager.list().await;
                let result = fluxdown_engine::plugin::page_scripts::query(&plugins, &self.db)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(fluxdown_protocol::PluginPageScriptsDto {
                    sequence: result.sequence,
                    epoch: result.epoch,
                    scripts: result
                        .scripts
                        .into_iter()
                        .map(|s| fluxdown_protocol::PluginPageScriptDto {
                            identity: s.identity,
                            plugin_name: s.plugin_name,
                            plugin_version: s.plugin_version,
                            id: s.id,
                            title: s.title,
                            matches: s.matches,
                            exclude_matches: s.exclude_matches,
                            run_at: s.run_at,
                            world: s.world,
                            all_frames: s.all_frames,
                            sha256: s.sha256,
                            bytes: s.bytes,
                        })
                        .collect(),
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_PAGE_SCRIPT_SOURCE => {
                let params =
                    parse_params::<fluxdown_protocol::PluginPageScriptSourceParams>(params)?;
                let manager = self.plugin_manager()?;
                let plugins = manager.list().await;
                let source = fluxdown_engine::plugin::page_scripts::source(
                    &plugins,
                    &params.identity,
                    &params.id,
                )
                .await
                .map_err(|error| invalid_argument("id", &error.to_string()))?;
                to_value(fluxdown_protocol::PluginPageScriptSourceDto {
                    identity: params.identity,
                    id: params.id,
                    sha256: source.sha256,
                    code: source.code,
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_UI_PACKAGE => {
                let params = parse_params::<fluxdown_protocol::PluginUiPackageParams>(params)?;
                let plugins = self.plugin_manager()?.list().await;
                let package = fluxdown_engine::plugin::ui_package::load(
                    &plugins,
                    &params.identity,
                    &params.view,
                )
                .await
                .map_err(|error| invalid_argument("view", &error.to_string()))?;
                to_value(plugin_host_rpc::ui_package_to_dto(package))
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_AUTH => {
                let request = parse_params::<fluxdown_protocol::PluginAuthRequest>(params)?;
                let result = self
                    .plugin_manager()?
                    .authenticate(
                        &request.identity,
                        fluxdown_engine::plugin::AuthRequest {
                            action: request.action,
                            site: request.site,
                            auth_ref: request.auth_ref,
                            session_id: request.session_id,
                            input: request.input,
                        },
                    )
                    .await
                    .map_err(|error| plugin_host_rpc::host_error("auth", &error))?;
                to_value(fluxdown_protocol::PluginAuthResponse {
                    status: result.status,
                    session_id: result.session_id,
                    challenge: result.challenge,
                    challenge_type: result.challenge_type,
                    message: result.message,
                    auth_ref: result.auth_ref,
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_SET_ENABLED => {
                let params = parse_params::<PluginEnabledParams>(params)?;
                let manager = self.plugin_manager()?;
                manager
                    .set_enabled(&params.identity, params.enabled)
                    .await
                    .map_err(|error| invalid_argument("identity", &error.to_string()))?;
                Ok(json!({ "ok": true }))
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_CONSENT => {
                let params = parse_params::<fluxdown_protocol::PluginConsentParams>(params)?;
                self.plugin_manager()?
                    .grant_consent(&params.identity, &params.permissions, &params.network_hosts)
                    .await
                    .map_err(|error| match error {
                        fluxdown_engine::plugin::PluginError::ManifestInvalid(message) => {
                            invalid_argument("permissions", &message)
                        }
                        other => invalid_argument("identity", &other.to_string()),
                    })?;
                Ok(json!({ "ok": true }))
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_AUDIT_LIST => {
                let params = parse_params::<fluxdown_protocol::PluginAuditListParams>(params)?;
                let (rows, next_before_id) = self
                    .plugin_manager()?
                    .audit_list(
                        params.identity.as_deref(),
                        params.before_id,
                        params.limit.unwrap_or(200),
                    )
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(fluxdown_protocol::PluginAuditListDto {
                    entries: rows
                        .into_iter()
                        .map(|row| fluxdown_protocol::PluginAuditEntryDto {
                            id: row.id,
                            at_ms: row.at_ms,
                            identity: row.plugin_id,
                            origin: row.origin,
                            action: row.action,
                            target: row.target,
                            outcome: row.outcome,
                            detail: row.detail,
                        })
                        .collect(),
                    next_before_id,
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_AUDIT_CLEAR => {
                let params = parse_params::<fluxdown_protocol::PluginAuditClearParams>(params)?;
                self.plugin_manager()?
                    .audit_clear(params.identity.as_deref())
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                Ok(json!({ "ok": true }))
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_AUDIT_RECORD => {
                let params = parse_params::<fluxdown_protocol::PluginAuditRecordParams>(params)?;
                let entries = params
                    .entries
                    .into_iter()
                    .map(
                        |entry| fluxdown_engine::plugin::manager::DesktopAuditEntry {
                            identity: entry.identity,
                            action: entry.action,
                            target: entry.target,
                            outcome: entry.outcome,
                            detail: entry.detail,
                        },
                    )
                    .collect();
                self.plugin_manager()?
                    .audit_record(entries)
                    .await
                    .map_err(|error| invalid_argument("entries", &error.to_string()))?;
                Ok(json!({ "ok": true }))
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_UPDATE_SETTINGS => {
                let params = parse_params::<PluginSettingsParams>(params)?;
                let entries = params.entries.into_iter().collect::<Vec<_>>();
                if params.lenient {
                    // 云同步应用插件配置：逐键校验，合法键写入，被拒的键逐条返回。
                    let rejected = self
                        .plugin_manager()?
                        .update_settings_lenient(&params.identity, &entries)
                        .await
                        // 被拒的单键已在结果里；到这里的是插件缺失 / 写库失败等整体错误，
                        // 不能报 InvalidArgument（agent 会当作旧 daemon 整批拒收而不再重试）。
                        .map_err(|error| internal_error(format!("{error:#}")))?;
                    return to_value(fluxdown_protocol::daemon::PluginSettingsUpdateResultDto {
                        ok: true,
                        rejected: rejected
                            .into_iter()
                            .map(|(key, message)| {
                                fluxdown_protocol::daemon::PluginSettingRejectionDto {
                                    key,
                                    message,
                                }
                            })
                            .collect(),
                    });
                }
                self.plugin_manager()?
                    .update_settings(&params.identity, &entries)
                    .await
                    .map_err(|error| match error {
                        fluxdown_engine::plugin::PluginError::InvalidSetting { key, message } => {
                            invalid_argument(&key, &message)
                        }
                        other => invalid_argument("entries", &other.to_string()),
                    })?;
                Ok(json!({ "ok": true }))
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_REMOVALS => {
                let removals = self
                    .plugin_manager()?
                    .removals()
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(fluxdown_protocol::daemon::PluginRemovalsDto { removals })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_INSTALL => {
                let params = parse_params::<PluginInstallParams>(params)?;
                let bytes = self
                    .blobs
                    .read(&params.blob_id, BlobKind::Plugin)
                    .await
                    .map_err(|error| invalid_argument("blobId", &error.to_string()))?;
                let identity = self
                    .plugin_manager()?
                    .install_from_zip(bytes)
                    .await
                    .map_err(|error| plugin_package_error(Some("blobId"), &error))?;
                self.blobs
                    .consume(&params.blob_id, BlobKind::Plugin)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                let missing_components = self.plugin_missing_components(&identity).await;
                to_value(fluxdown_protocol::InstalledPlugin {
                    identity,
                    missing_components,
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_INSTALL_DEV => {
                let request = parse_params::<fluxdown_protocol::InstallPluginDevRequest>(params)?;
                let identity = self
                    .plugin_manager()?
                    .install_dev(std::path::Path::new(&request.dir_path))
                    .await
                    .map_err(|error| plugin_package_error(Some("dirPath"), &error))?;
                let missing_components = self.plugin_missing_components(&identity).await;
                to_value(fluxdown_protocol::InstalledPlugin {
                    identity,
                    missing_components,
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_RELOAD_DEV => {
                let params = parse_params::<PluginIdentityParams>(params)?;
                let result = self.plugin_manager()?.reload_dev(&params.identity).await;
                result.map_err(|error| plugin_package_error(Some("identity"), &error))?;
                let missing_components = self.plugin_missing_components(&params.identity).await;
                to_value(fluxdown_protocol::InstalledPlugin {
                    identity: params.identity,
                    missing_components,
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_UNINSTALL => {
                let params = parse_params::<PluginIdentityParams>(params)?;
                self.plugin_manager()?
                    .uninstall(&params.identity)
                    .await
                    .map_err(|error| invalid_argument("identity", &error.to_string()))?;
                Ok(json!({ "ok": true }))
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_MARKET_LIST => {
                let index = self
                    .market_client()
                    .await?
                    .fetch_index()
                    .await
                    .map_err(|error| market_error(&error))?;
                // 被标记 vulnerable / malicious 的版本：已装的同版本插件强制禁用。
                let revoked: std::collections::HashSet<(String, String)> = index
                    .entries
                    .iter()
                    .filter(|entry| matches!(entry.yanked.as_str(), "vulnerable" | "malicious"))
                    .map(|entry| (entry.plugin_id.clone(), entry.version.clone()))
                    .collect();
                // 撤回结果由引擎经 `PluginsChanged` 广播，这里无需再发。
                self.plugin_manager()?
                    .apply_market_revocations(&revoked)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(
                    index
                        .entries
                        .into_iter()
                        .map(fluxdown_engine_protocol::market_entry_to_dto)
                        .collect::<Vec<_>>(),
                )
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_MARKET_INSTALL => {
                let request = parse_params::<fluxdown_protocol::MarketInstallRequest>(params)?;
                let identity = self
                    .market_client()
                    .await?
                    .install_latest(&request.plugin_id, request.version.as_deref())
                    .await
                    .map_err(|error| market_error(&error))?;
                let missing_components = self.plugin_missing_components(&identity).await;
                to_value(fluxdown_protocol::InstalledPlugin {
                    identity,
                    missing_components,
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_INSTALL_PRIVATE => {
                let params = parse_params::<fluxdown_protocol::PluginInstallPrivateParams>(params)?;
                if params.entry.channel.as_deref() != Some("private") {
                    return Err(invalid_argument(
                        "entry",
                        "private plugin entry must declare channel \"private\"",
                    ));
                }
                let bytes = self
                    .blobs
                    .read(&params.blob_id, BlobKind::Plugin)
                    .await
                    .map_err(|error| invalid_argument("blobId", &error.to_string()))?;
                let entry = fluxdown_engine_protocol::market_entry_from_dto(params.entry);
                let identity = fluxdown_engine::plugin::install_private_package(
                    self.plugin_manager()?,
                    bytes,
                    &entry,
                )
                .await
                .map_err(|error| market_error(&error))?;
                self.blobs
                    .consume(&params.blob_id, BlobKind::Plugin)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                let missing_components = self.plugin_missing_components(&identity).await;
                to_value(fluxdown_protocol::InstalledPlugin {
                    identity,
                    missing_components,
                })
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_REVOKE_PRIVATE => {
                let params = parse_params::<fluxdown_protocol::PluginRevokePrivateParams>(params)?;
                let revoked: std::collections::HashSet<(String, String)> = params
                    .revoked
                    .into_iter()
                    .map(|item| (item.plugin_id, item.version))
                    .collect();
                // 撤回结果由引擎经 `PluginsChanged` / `PluginAutoDisabled` 广播，这里无需再发。
                let scope: Option<std::collections::HashSet<String>> =
                    params.scope.map(|scope| scope.into_iter().collect());
                self.plugin_manager()?
                    .apply_private_revocations(&revoked, scope.as_ref())
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                Ok(json!({ "ok": true }))
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_IGNORE_RETRY => {
                let params = parse_params::<TaskIdParams>(params)?;
                if self.task(&params.task_id).is_none() {
                    return Err(not_found());
                }
                self.plugin_manager()?
                    .clear_task_resolver(&params.task_id)
                    .await
                    .map_err(|error| match error {
                        fluxdown_engine::plugin::PluginError::InvalidSetting { key, message } => {
                            invalid_argument(&key, &message)
                        }
                        other => internal_error(format!("{other:#}")),
                    })?;
                self.execute_unit(ActorOperation::ResumeTask {
                    task_id: params.task_id,
                })
                .await
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_SITE_DEFAULTS => {
                let defaults = self
                    .plugin_manager()?
                    .site_defaults()
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(
                    defaults
                        .into_iter()
                        .map(|entry| fluxdown_protocol::PluginSiteDefaultDto {
                            site: entry.site,
                            identity: entry.identity,
                            candidates: entry.candidates,
                            automatic: entry.automatic,
                        })
                        .collect::<Vec<_>>(),
                )
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_SET_SITE_DEFAULT => {
                let params = parse_params::<fluxdown_protocol::PluginSetSiteDefaultParams>(params)?;
                self.plugin_manager()?
                    .set_site_default(&params.site, params.identity.as_deref(), &params.candidates)
                    .await
                    .map_err(|error| match error {
                        fluxdown_engine::plugin::PluginError::InvalidSetting { key, message } => {
                            invalid_argument(&key, &message)
                        }
                        other => internal_error(format!("{other:#}")),
                    })?;
                Ok(json!({ "ok": true }))
            }
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_ARCHIVE_RULES => self.plugin_host_call(method_name, params).await,
            #[cfg(feature = "plugins")]
            method::DAEMON_PLUGIN_VIEW_OPEN
            | method::DAEMON_PLUGIN_VIEW_EVENT
            | method::DAEMON_PLUGIN_VIEW_CLOSE
            | method::DAEMON_PLUGIN_VIEW_SNAPSHOT
            | method::DAEMON_PLUGIN_VIEW_IMAGE
            | method::DAEMON_PLUGIN_VIEW_SET_LOCALE
            | method::DAEMON_PLUGIN_VIEW_KEEPALIVE
            | method::DAEMON_PLUGIN_COMMAND
            | method::DAEMON_PLUGIN_INVOKE
            | method::DAEMON_PLUGIN_PAGE_INVOKE => self.plugin_host_call(method_name, params).await,
            #[cfg(not(feature = "plugins"))]
            method::DAEMON_PLUGIN_VIEW_OPEN
            | method::DAEMON_PLUGIN_VIEW_EVENT
            | method::DAEMON_PLUGIN_VIEW_CLOSE
            | method::DAEMON_PLUGIN_VIEW_SNAPSHOT
            | method::DAEMON_PLUGIN_VIEW_IMAGE
            | method::DAEMON_PLUGIN_VIEW_SET_LOCALE
            | method::DAEMON_PLUGIN_VIEW_KEEPALIVE
            | method::DAEMON_PLUGIN_COMMAND
            | method::DAEMON_PLUGIN_INVOKE
            | method::DAEMON_PLUGIN_PAGE_INVOKE => {
                Err(unsupported_error("daemon was built without plugin support"))
            }
            #[cfg(not(feature = "plugins"))]
            method::DAEMON_PLUGIN_LIST
            | method::DAEMON_PLUGIN_SNIFF_RULES
            | method::DAEMON_PLUGIN_PAGE_SCRIPTS
            | method::DAEMON_PLUGIN_PAGE_SCRIPT_SOURCE
            | method::DAEMON_PLUGIN_UI_PACKAGE
            | method::DAEMON_PLUGIN_SET_ENABLED
            | method::DAEMON_PLUGIN_UPDATE_SETTINGS
            | method::DAEMON_PLUGIN_INSTALL
            | method::DAEMON_PLUGIN_INSTALL_DEV
            | method::DAEMON_PLUGIN_RELOAD_DEV
            | method::DAEMON_PLUGIN_UNINSTALL
            | method::DAEMON_PLUGIN_REMOVALS
            | method::DAEMON_PLUGIN_MARKET_LIST
            | method::DAEMON_PLUGIN_MARKET_INSTALL
            | method::DAEMON_PLUGIN_IGNORE_RETRY
            | method::DAEMON_PLUGIN_ARCHIVE_RULES
            | method::DAEMON_PLUGIN_SITE_DEFAULTS
            | method::DAEMON_PLUGIN_SET_SITE_DEFAULT
            | method::DAEMON_PLUGIN_CONSENT
            | method::DAEMON_PLUGIN_AUDIT_LIST
            | method::DAEMON_PLUGIN_AUDIT_CLEAR
            | method::DAEMON_PLUGIN_AUDIT_RECORD => {
                Err(unsupported_error("daemon was built without plugin support"))
            }
            #[cfg(feature = "components")]
            method::DAEMON_COMPONENT_GET => {
                let params = parse_params::<fluxdown_protocol::ComponentParams>(params)?;
                to_value(self.component_status(params.component).await)
            }
            #[cfg(feature = "components")]
            method::DAEMON_COMPONENT_LIST_VERSIONS => {
                let params = parse_params::<fluxdown_protocol::ComponentParams>(params)?;
                to_value(self.component_versions(params.component).await?)
            }
            #[cfg(feature = "components")]
            method::DAEMON_COMPONENT_INSTALL => {
                let params = parse_params::<fluxdown_protocol::ComponentInstallParams>(params)?;
                self.install_component(params.component, params.version)
                    .await
            }
            #[cfg(feature = "components")]
            method::DAEMON_COMPONENT_UNINSTALL => {
                let params = parse_params::<fluxdown_protocol::ComponentParams>(params)?;
                self.uninstall_component(params.component).await
            }
            #[cfg(not(feature = "components"))]
            method::DAEMON_COMPONENT_GET
            | method::DAEMON_COMPONENT_LIST_VERSIONS
            | method::DAEMON_COMPONENT_INSTALL
            | method::DAEMON_COMPONENT_UNINSTALL => Err(unsupported_error(
                "daemon was built without component support",
            )),
            method::DAEMON_WEBHOOK_GET => {
                match self.actor.execute(ActorOperation::WebhookDeliveries).await {
                    Ok(ActorResult::WebhookDeliveries(deliveries)) => {
                        to_value(fluxdown_protocol::WebhookDeliveriesResponse {
                            deliveries: deliveries
                                .into_iter()
                                .map(fluxdown_engine_protocol::webhook_delivery_to_dto)
                                .collect(),
                            presets: fluxdown_engine::webhook::preset_catalog()
                                .into_iter()
                                .map(fluxdown_engine_protocol::webhook_preset_to_dto)
                                .collect(),
                            variables: fluxdown_engine::webhook::TEMPLATE_VARIABLES
                                .iter()
                                .map(|variable| (*variable).to_owned())
                                .collect(),
                        })
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_WEBHOOK_CLEAR_DELIVERIES => {
                self.execute_unit(ActorOperation::WebhookClear).await
            }
            method::DAEMON_WEBHOOK_SIMULATE => {
                match self.actor.execute(ActorOperation::WebhookSimulate).await {
                    Ok(ActorResult::WebhookSimulation(dispatched)) => {
                        to_value(fluxdown_protocol::WebhookSimulateResponse {
                            dispatched: i32::try_from(dispatched).unwrap_or(i32::MAX),
                        })
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_WEBHOOK_TEST => {
                let request = parse_params::<fluxdown_protocol::WebhookTestRequest>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::WebhookTest {
                        endpoint_json: request.endpoint.to_string(),
                    })
                    .await
                {
                    Ok(ActorResult::WebhookTest(delivery)) => {
                        to_value(fluxdown_protocol::WebhookTestResponse {
                            success: delivery.success,
                            status_code: delivery.status_code,
                            latency_ms: delivery.latency_ms,
                            error: delivery.error.clone(),
                        })
                    }
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_CDN_REPORTS_PEEK => {
                match self.actor.execute(ActorOperation::CdnReportsPeek).await {
                    Ok(ActorResult::CdnLease(lease)) => to_value(lease),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_CDN_REPORTS_ACK => {
                let params = parse_params::<CdnReportAckParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::CdnReportsAck {
                        batch_id: params.batch_id,
                    })
                    .await
                {
                    Ok(ActorResult::Boolean(true)) => Ok(json!({ "ok": true })),
                    Ok(ActorResult::Boolean(false)) => Err(RpcErrorObject::application(
                        "CDN report lease does not match",
                        RpcErrorData::new(ApplicationErrorCode::Conflict, false),
                    )),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_CDN_CONFIG_APPLY => {
                let params = parse_params::<CdnConfigApplyParams>(params)?;
                self.execute_unit(ActorOperation::CdnConfigApply {
                    values: params.values,
                })
                .await
            }
            method::DAEMON_COMMUNITY_CONFIGURE => {
                let community = self.community(is_local_agent)?;
                let params = parse_params::<fluxdown_protocol::CommunityConfigureParams>(params)?;
                community.configure(params.session, params.forget).await?;
                Ok(json!({ "ok": true }))
            }
            method::DAEMON_COMMUNITY_CALLS => {
                let calls = self.community(is_local_agent)?.calls.take().await;
                to_value(fluxdown_protocol::CommunityCallsDto { calls })
            }
            method::DAEMON_COMMUNITY_ANSWER => {
                let community = self.community(is_local_agent)?;
                let params = parse_params::<fluxdown_protocol::CommunityAnswerParams>(params)?;
                community.calls.answer(params.id, params.answer);
                Ok(json!({ "ok": true }))
            }
            method::DAEMON_EGRESS_PLAN => {
                let params = parse_params::<fluxdown_protocol::EgressPlanParams>(params)?;
                if params.url.trim().is_empty() {
                    return Err(invalid_argument("url", "url is required"));
                }
                let plan = self
                    .egress
                    .plan(&params.url, params.verified_payload)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                to_value(fluxdown_engine_protocol::egress_plan_to_dto(plan))
            }
            method::DAEMON_NET_INTERFACES => {
                to_value(fluxdown_engine_protocol::net_interfaces_to_dto(
                    fluxdown_engine::net_iface::collect().await,
                ))
            }
            method::DAEMON_NET_MEASURE_ROUTES => {
                require_local_agent(is_local_agent)?;
                let params = parse_params::<fluxdown_protocol::NetMeasureParams>(params)?;
                let request = fluxdown_engine_protocol::net_measure_request(params);
                match self
                    .actor
                    .execute(ActorOperation::MeasureRoutes { request })
                    .await
                {
                    Ok(ActorResult::NetMeasure(result)) => to_value(result),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            #[cfg(feature = "bt")]
            method::DAEMON_BT_GUARD_STATE
            | method::DAEMON_BT_GUARD_ENTRIES_LIST
            | method::DAEMON_BT_GUARD_ENTRIES_ADD
            | method::DAEMON_BT_GUARD_ENTRIES_REMOVE
            | method::DAEMON_BT_GUARD_EVENTS_LIST
            | method::DAEMON_BT_GUARD_EXPORT
            | method::DAEMON_BT_GUARD_FILTER_SOURCES_REFRESH
            | method::DAEMON_BT_GUARD_CLOUD_REFRESH
            | method::DAEMON_BT_GUARD_CLOUD_APPLY
            | method::DAEMON_BT_GUARD_EVIDENCE_DRAIN => {
                self.bt_guard_call(is_local_agent, method_name, params)
                    .await
            }
            #[cfg(not(feature = "bt"))]
            method::DAEMON_BT_GUARD_STATE
            | method::DAEMON_BT_GUARD_ENTRIES_LIST
            | method::DAEMON_BT_GUARD_ENTRIES_ADD
            | method::DAEMON_BT_GUARD_ENTRIES_REMOVE
            | method::DAEMON_BT_GUARD_EVENTS_LIST
            | method::DAEMON_BT_GUARD_EXPORT
            | method::DAEMON_BT_GUARD_FILTER_SOURCES_REFRESH
            | method::DAEMON_BT_GUARD_CLOUD_REFRESH
            | method::DAEMON_BT_GUARD_CLOUD_APPLY
            | method::DAEMON_BT_GUARD_EVIDENCE_DRAIN => Err(unsupported_error(
                "daemon was built without BitTorrent support",
            )),
            method::DAEMON_BT_TRACKER_SUBSCRIPTION_REFRESH => {
                match self
                    .actor
                    .execute(ActorOperation::RefreshTrackerSubscription)
                    .await
                {
                    Ok(ActorResult::TrackerRefresh(response)) => to_value(response),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_ED2K_SERVER_SUBSCRIPTION_REFRESH => {
                match self
                    .actor
                    .execute(ActorOperation::RefreshEd2kServerSubscription)
                    .await
                {
                    Ok(ActorResult::Ed2kRefresh(response)) => to_value(response),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_ED2K_NODES_SUBSCRIPTION_REFRESH => {
                match self.actor.execute(ActorOperation::RefreshEd2kNodes).await {
                    Ok(ActorResult::Ed2kNodesRefresh(response)) => to_value(response),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_ED2K_ID_CHECK => {
                // 参数整体可省略（旧调用方 / 详情页）：等同 `auto`。
                let params = match params {
                    Some(Value::Null) | None => fluxdown_protocol::Ed2kIdCheckParams::default(),
                    params => parse_params::<fluxdown_protocol::Ed2kIdCheckParams>(params)?,
                };
                match self
                    .actor
                    .execute(ActorOperation::Ed2kIdCheck { params })
                    .await
                {
                    Ok(ActorResult::Ed2kNetwork(network)) => to_value(*network),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_ED2K_KAD_BOOTSTRAP => {
                let params = parse_params::<fluxdown_protocol::Ed2kKadBootstrapParams>(params)?;
                match self
                    .actor
                    .execute(ActorOperation::Ed2kKadBootstrap { params })
                    .await
                {
                    Ok(ActorResult::Ed2kKadBootstrap(result)) => to_value(*result),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_DIAGNOSTICS_DESCRIBE => {
                let (tasks, queues, groups, config_revision, components) =
                    self.events.inspect(|snapshot| {
                        (
                            snapshot.tasks.len(),
                            snapshot.queues.len(),
                            snapshot.groups.len(),
                            snapshot.config.revision,
                            snapshot.components.clone(),
                        )
                    });
                Ok(json!({
                    "service": self.hello,
                    "tasks": tasks,
                    "queues": queues,
                    "groups": groups,
                    "configRevision": config_revision,
                    "logDir": fluxdown_engine::logger::log_dir().display().to_string(),
                    "components": components,
                }))
            }
            method::DAEMON_DIAGNOSTICS_DIRECTORY => {
                require_local_agent(is_local_agent)?;
                self.demo_forbid("directory diagnostics")?;
                let params = params.unwrap_or_default();
                let field = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
                let stale = || conflict_error("directory check expired or unavailable");
                match field("action") {
                    "open" => to_value(
                        self.directory_checks
                            .open(field("path").into())
                            .await
                            .map_err(|error| match error {
                                crate::directory_check::OpenError::Busy => stale(),
                                crate::directory_check::OpenError::Unavailable => {
                                    RpcErrorObject::application(
                                        "download directory unavailable",
                                        RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
                                            .with_reason(
                                                fluxdown_protocol::ErrorReason::SaveDirUnavailable,
                                            ),
                                    )
                                }
                            })?,
                    ),
                    "run" => to_value(
                        self.directory_checks
                            .run(field("key"))
                            .await
                            .ok_or_else(stale)?,
                    ),
                    "discard" => {
                        self.directory_checks.discard(field("key"));
                        Ok(Value::Null)
                    }
                    _ => Err(invalid_argument("action", "invalid directory check")),
                }
            }
            method::DAEMON_DIAGNOSTICS_PROBE => {
                require_local_agent(is_local_agent)?;
                let params =
                    parse_optional_params::<fluxdown_protocol::DiagnosticsProbeParams>(params)?;
                to_value(self.doctor_probe(params).await)
            }
            method::DAEMON_DIAGNOSTICS_FIX_COMPONENT => {
                require_local_agent(is_local_agent)?;
                let params = parse_params::<fluxdown_protocol::ComponentRepairParams>(params)?;
                let components =
                    crate::doctor_probe::component_paths(&self.db, &self.data_dir).await;
                match crate::doctor_probe::fix_component(components, &self.data_dir, &params.name)
                    .await
                {
                    Ok(probe) => to_value(probe),
                    Err(
                        error @ (crate::doctor_probe::FixComponentError::NotFound(_)
                        | crate::doctor_probe::FixComponentError::NotManaged(_)),
                    ) => Err(invalid_argument("name", &error.to_string())),
                    Err(error) => Err(internal_error(error.to_string())),
                }
            }
            method::DAEMON_DIAGNOSTICS_PREPARE_LOG_EXPORT => {
                let mut snapshot = self.events.snapshot();
                if let SnapshotBody::Daemon(body) = &mut snapshot.body {
                    crate::log_redact::redact_snapshot(body);
                }
                let bytes = serde_json::to_vec(&snapshot)
                    .map_err(|error| internal_error(error.to_string()))?;
                let export_id = self
                    .blobs
                    .put(BlobKind::Logs, &bytes)
                    .await
                    .map_err(|error| internal_error(format!("{error:#}")))?;
                Ok(json!({ "exportId": export_id }))
            }
            method::DAEMON_MIGRATION_LINK_EXPORT => {
                require_local_agent(is_local_agent)?;
                match self
                    .actor
                    .execute(ActorOperation::MigrationLinkExport)
                    .await
                {
                    Ok(ActorResult::LinkMigration(export)) => to_value(export),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_MIGRATION_LINK_ACK => {
                require_local_agent(is_local_agent)?;
                let params = parse_params::<MigrationAckParams>(params)?;
                self.execute_unit(ActorOperation::MigrationLinkAck {
                    revision: params.revision,
                })
                .await
            }
            method::DAEMON_MIGRATION_GATEWAY_EXPORT => {
                require_local_agent(is_local_agent)?;
                match self
                    .actor
                    .execute(ActorOperation::MigrationGatewayExport)
                    .await
                {
                    Ok(ActorResult::GatewayMigration(export)) => to_value(export),
                    Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
                    Err(error) => Err(actor_error(error)),
                }
            }
            method::DAEMON_MIGRATION_GATEWAY_ACK => {
                require_local_agent(is_local_agent)?;
                let params = parse_params::<MigrationAckParams>(params)?;
                self.execute_unit(ActorOperation::MigrationGatewayAck {
                    revision: params.revision,
                })
                .await
            }
            method::DAEMON_SELECTION_SUBSCRIBE => {
                self.selections.subscribe(connection_id.to_owned());
                Ok(json!({ "ok": true }))
            }
            method::DAEMON_SELECTION_UNSUBSCRIBE => {
                self.selections.unsubscribe(connection_id);
                Ok(json!({ "ok": true }))
            }
            method::DAEMON_SELECTION_RESOLVE => {
                let resolution = parse_params::<SelectionResolutionDto>(params)?;
                self.selections.resolve(resolution).map_err(|error| {
                    use crate::selection::SelectionError;
                    let data = match error {
                        SelectionError::NotFound => {
                            RpcErrorData::new(ApplicationErrorCode::NotFound, false)
                        }
                        SelectionError::Conflict => {
                            RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                        }
                        SelectionError::InvalidOutcome | SelectionError::HlsCancel => {
                            RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
                        }
                        SelectionError::InvalidSaveDir => {
                            let mut data =
                                RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
                                    .with_reason(
                                        fluxdown_protocol::ErrorReason::SaveDirUnavailable,
                                    );
                            data.field = Some("saveDir".to_owned());
                            data
                        }
                    };
                    RpcErrorObject::application(error.to_string(), data)
                })?;
                Ok(json!({ "ok": true }))
            }
            _ => Err(RpcErrorObject::application(
                "method is not supported by this daemon build",
                RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
            )),
        }
    }

    #[cfg(feature = "bt")]
    async fn create_from_torrent(&self, params: Option<Value>) -> Result<Value, RpcErrorObject> {
        self.demo_forbid("torrent attachments")?;
        let params = parse_params::<fluxdown_protocol::DaemonCreateFromTorrentParams>(params)?;
        let task = self.task(&params.task_id).ok_or_else(not_found)?;
        let bytes = crate::torrent_import::read_completed_torrent(&task).await?;
        if !self.task(&params.task_id).is_some_and(|current| {
            current.status == 3
                && !current.file_missing
                && current.file_name == task.file_name
                && current.save_dir == task.save_dir
        }) {
            return Err(RpcErrorObject::application(
                "the source torrent task changed while reading its artifact",
                RpcErrorData::new(ApplicationErrorCode::Conflict, false),
            ));
        }
        let request = fluxdown_protocol::CreateTaskRequest {
            url: format!("torrent-file://{}", task.file_name),
            file_name: String::new(),
            save_dir: task.save_dir,
            queue_id: task.queue_id,
            segments: 0,
            cookies: String::new(),
            referrer: String::new(),
            proxy_url: String::new(),
            user_agent: String::new(),
            checksum: String::new(),
            ignore_tls_errors: false,
            headers: None,
            torrent_b64: None,
            method: None,
            body: None,
            audio_url: None,
            start_paused: false,
            http_user: String::new(),
            http_password: String::new(),
            save_site_auth: false,
        };
        match self
            .actor
            .execute(ActorOperation::CreateTask(Box::new(NewTask::new(
                request, bytes,
            ))))
            .await
        {
            Ok(ActorResult::Created(task_id) | ActorResult::ExistingTask(task_id)) => {
                Ok(json!({ "taskId": task_id }))
            }
            Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => Err(actor_error(error)),
        }
    }

    /// `daemon.task.createFromTorrentUrl`：先在 actor 之外取回种子字节并校验，再建 BT 任务。
    /// 取不到有效种子时报错，不退化成把 `.torrent` 当普通文件下载。
    #[cfg(feature = "bt")]
    async fn create_from_torrent_url(
        &self,
        params: Option<Value>,
    ) -> Result<Value, RpcErrorObject> {
        self.demo_forbid("torrent attachments")?;
        let params = parse_params::<fluxdown_protocol::DaemonCreateFromTorrentUrlParams>(params)?;
        let request = params.request;
        let fetch = fluxdown_engine::download_manager::TorrentUrlFetch {
            url: request.url.clone(),
            cookies: request.cookies.clone(),
            referrer: request.referrer.clone(),
            user_agent: request.user_agent.clone(),
            proxy_url: request.proxy_url.clone(),
            queue_id: request.queue_id.clone(),
        };
        let bytes = match self
            .actor
            .execute(ActorOperation::FetchTorrentUrl(fetch))
            .await
        {
            Ok(ActorResult::TorrentBytes(Ok(bytes))) => bytes,
            Ok(ActorResult::TorrentBytes(Err(error))) => {
                return Err(invalid_argument(
                    "url",
                    &format!("could not fetch the torrent file: {error}"),
                ));
            }
            Ok(_) => return Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => return Err(actor_error(error)),
        };
        let bytes = crate::torrent_import::validated_metainfo(bytes, "url").await?;
        let mut task = NewTask::new(request, bytes);
        task.unattended = params.unattended;
        match self
            .actor
            .execute(ActorOperation::CreateTask(Box::new(task)))
            .await
        {
            Ok(ActorResult::Created(task_id) | ActorResult::ExistingTask(task_id)) => {
                Ok(json!({ "taskId": task_id }))
            }
            Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => Err(actor_error(error)),
        }
    }

    async fn preflight_create(&self, params: Option<Value>) -> Result<Value, RpcErrorObject> {
        self.demo_forbid("download preflight")?;
        let params = parse_params::<fluxdown_protocol::TaskCreatePreflightParams>(params)?;
        let save_dir = if params.file_name.trim().is_empty() {
            params.save_dir
        } else {
            crate::actor::resolve_save_dir(&self.db, params.save_dir)
                .await
                .map_err(|error| internal_error(format!("{error:#}")))?
        };
        let route = params
            .category_route
            .map(fluxdown_engine_protocol::category_route_to_engine);
        let (active_duplicate, file_conflict) =
            fluxdown_engine::download_manager::preflight_create(
                &self.db,
                &params.url,
                &save_dir,
                &params.file_name,
                &params.name_hint,
                route.as_ref(),
            )
            .await
            .map_err(|error| internal_error(format!("{error:#}")))?;
        to_value(fluxdown_protocol::TaskCreatePreflightResult {
            active_duplicate,
            file_conflict,
        })
    }

    /// 校验新建参数并读出上传的种子内容。
    async fn new_task(
        &self,
        params: DaemonCreateTaskParams,
        record_flv: bool,
    ) -> Result<NewTask, RpcErrorObject> {
        self.demo_guard(&params.request.url)?;
        if record_flv {
            validate_recording_headers(&params)?;
        }
        if record_flv
            && (params.torrent_blob_id.is_some()
                || params.request.torrent_b64.is_some()
                || params.request.audio_url.is_some()
                || params.hls_hint
                || params.unattended
                || params.browser_source.is_some()
                || !params.request.checksum.is_empty()
                || params.request.body.is_some()
                || params
                    .request
                    .method
                    .as_deref()
                    .is_some_and(|m| !m.eq_ignore_ascii_case("GET"))
                || !params
                    .request
                    .url
                    .split_once("://")
                    .is_some_and(|(scheme, rest)| {
                        !rest.is_empty()
                            && (scheme.eq_ignore_ascii_case("http")
                                || scheme.eq_ignore_ascii_case("https"))
                    }))
        {
            return Err(invalid_argument(
                "request",
                "recording requires one direct HTTP(S) GET",
            ));
        }
        if params.torrent_blob_id.is_some()
            || params.request.torrent_b64.is_some()
            || params.request.audio_url.is_some()
        {
            self.demo_forbid("torrent / audio attachments")?;
        }
        if params.torrent_blob_id.is_some() && params.request.torrent_b64.is_some() {
            return Err(invalid_argument(
                "torrentBlobId",
                "torrentBlobId and torrentB64 are mutually exclusive",
            ));
        }
        let bytes = match params.torrent_blob_id.as_deref() {
            Some(blob_id) => {
                self.blobs
                    .read(blob_id, BlobKind::Torrent)
                    .await
                    .map_err(|error| {
                        RpcErrorObject::application(
                            error.to_string(),
                            RpcErrorData::new(ApplicationErrorCode::NotFound, false),
                        )
                    })?
            }
            None => Vec::new(),
        };
        Ok(NewTask {
            request: params.request,
            torrent_file_bytes: bytes,
            hint_file_size: params.hint_file_size.filter(|size| *size > 0).unwrap_or(0),
            hls_hint: params.hls_hint,
            record_flv,
            name_hint: params.name_hint.unwrap_or_default(),
            name_is_hint: params.name_is_hint,
            browser_source: params.browser_source,
            unattended: params.unattended,
            fresh_download: params.fresh_download,
            category_route: params.category_route,
        })
    }

    async fn create_task(
        &self,
        params: Option<Value>,
        record_flv: bool,
    ) -> Result<Value, RpcErrorObject> {
        let params = parse_params::<DaemonCreateTaskParams>(params)?;
        let torrent_blob_id = params.torrent_blob_id.clone();
        let task = Box::new(self.new_task(params, record_flv).await?);
        match self.actor.execute(ActorOperation::CreateTask(task)).await {
            Ok(ActorResult::Created(task_id)) => {
                if let Some(blob_id) = torrent_blob_id
                    && let Err(error) = self.blobs.consume(&blob_id, BlobKind::Torrent).await
                {
                    // The task has committed; blob cleanup cannot revoke its receipt.
                    tracing::warn!(%error, %task_id, "committed torrent blob cleanup failed");
                }
                to_value(json!({ "taskId": task_id, "created": true }))
            }
            Ok(ActorResult::ExistingTask(task_id)) => {
                to_value(json!({ "taskId": task_id, "created": false }))
            }
            Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => Err(actor_error(error)),
        }
    }

    /// `daemon.task.seedLocal`：现成 `.torrent`（有大小上限）从 daemon 主机读取，否则在 actor 之外
    /// 为内容路径生成种子（哈希耗时与数据量成正比，故走慢方法通道），按需写出 `.torrent`，
    /// 再交 actor 登记并开始做种（`createOnly` 时只生成、不建任务）。
    #[cfg(feature = "bt")]
    async fn seed_local(&self, params: Option<Value>) -> Result<Value, RpcErrorObject> {
        let params = parse_params::<fluxdown_protocol::DaemonSeedLocalParams>(params)?;
        if params.path.trim().is_empty() {
            return Err(invalid_argument("path", "path is required"));
        }
        let torrent_path = params
            .torrent_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty());
        let torrent_output = params.torrent_output.trim();
        if params.create_only {
            if torrent_output.is_empty() {
                return Err(invalid_argument(
                    "torrentOutput",
                    "torrentOutput is required with createOnly",
                ));
            }
            if torrent_path.is_some() {
                return Err(invalid_argument(
                    "createOnly",
                    "createOnly generates a torrent; it cannot be combined with torrentPath",
                ));
            }
        }
        if !torrent_output.is_empty() && !std::path::Path::new(torrent_output).is_absolute() {
            return Err(invalid_argument(
                "torrentOutput",
                "torrentOutput must be an absolute path",
            ));
        }
        let (torrent_bytes, generated) = match torrent_path {
            Some(torrent_path) => {
                let metadata = tokio::fs::metadata(torrent_path)
                    .await
                    .map_err(|error| invalid_argument("torrentPath", &error.to_string()))?;
                if !metadata.is_file() || metadata.len() > SEED_LOCAL_TORRENT_MAX_BYTES {
                    return Err(invalid_argument(
                        "torrentPath",
                        "torrentPath must be a .torrent file no larger than 32 MiB",
                    ));
                }
                let bytes = tokio::fs::read(torrent_path)
                    .await
                    .map_err(|error| invalid_argument("torrentPath", &error.to_string()))?;
                (bytes, false)
            }
            None => {
                let options = seed_local_build_options(&params)?;
                let bytes = fluxdown_engine::bt_local_seed::build_torrent(
                    std::path::Path::new(&params.path),
                    &options,
                )
                .await
                .map_err(|error| match error {
                    fluxdown_engine::bt_local_seed::LocalSeedError::InvalidArgument(message) => {
                        invalid_argument("path", &message)
                    }
                    fluxdown_engine::bt_local_seed::LocalSeedError::Operation(message) => {
                        internal_error(message)
                    }
                    error @ fluxdown_engine::bt_local_seed::LocalSeedError::Duplicate { .. } => {
                        internal_error(error.to_string())
                    }
                })?;
                (bytes, true)
            }
        };
        if !torrent_output.is_empty() {
            write_torrent_output(std::path::Path::new(torrent_output), &torrent_bytes).await?;
        }
        if params.create_only {
            return to_value(fluxdown_protocol::SeedLocalResultDto {
                torrent_path: torrent_output.to_owned(),
                ..Default::default()
            });
        }
        let torrent_output = torrent_output.to_owned();
        match self
            .actor
            .execute(ActorOperation::SeedLocal {
                path: params.path,
                torrent_bytes,
                options: SeedLocalOptions {
                    unlimited: params.unlimited,
                    super_seeding: params.super_seeding,
                    // 刚为这份数据生成的种子不必再算一遍（qBittorrent「制作 Torrent 后开始做种」同样
                    // 跳过校验）；现成种子只在用户声明数据可信时跳过。
                    skip_check: generated || params.skip_check,
                },
            })
            .await
        {
            Ok(ActorResult::SeedLocal(mut result)) => {
                result.torrent_path = torrent_output;
                to_value(result)
            }
            Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => Err(actor_error(error)),
        }
    }

    /// 不带 BT 的构建：`daemon.task.seedLocal` 由 actor 统一回「不支持的协议」。
    #[cfg(not(feature = "bt"))]
    async fn seed_local(&self, params: Option<Value>) -> Result<Value, RpcErrorObject> {
        let params = parse_params::<fluxdown_protocol::DaemonSeedLocalParams>(params)?;
        match self
            .actor
            .execute(ActorOperation::SeedLocal {
                path: params.path,
                torrent_bytes: Vec::new(),
                options: SeedLocalOptions::default(),
            })
            .await
        {
            Ok(ActorResult::SeedLocal(result)) => to_value(result),
            Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => Err(actor_error(error)),
        }
    }

    /// `daemon.task.createMany`：校验整块参数（任何一项违规都是整体 `InvalidArgument`），
    /// 逐条过演示模式守卫，然后交给 actor 在一个事务内落库。逐项拒绝（thunder 解码失败、
    /// BT 被禁用、checksum 畸形…）以 `results[i].error` 返回，不影响同块其它项。
    async fn create_tasks(&self, params: Option<Value>) -> Result<Value, RpcErrorObject> {
        let params = parse_params::<DaemonCreateTasksParams>(params)?;
        validate_create_tasks(&params)?;
        for item in &params.items {
            self.demo_guard(&item.url)?;
        }
        let DaemonCreateTasksParams {
            batch_id,
            common,
            items,
            category_route,
        } = params;
        match self
            .actor
            .execute(ActorOperation::CreateTasks {
                batch_id,
                common: Box::new(common),
                items,
                category_route,
            })
            .await
        {
            Ok(ActorResult::CreatedMany(results)) => to_value(DaemonCreateTasksResult { results }),
            Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => Err(actor_error(error)),
        }
    }

    async fn execute_unit(&self, operation: ActorOperation) -> Result<Value, RpcErrorObject> {
        match self.actor.execute(operation).await {
            Ok(ActorResult::Unit) => Ok(json!({ "ok": true })),
            Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => Err(actor_error(error)),
        }
    }

    /// 站点凭据表写操作：返回更新后的脱敏列表。
    async fn site_auth_operation(
        &self,
        operation: ActorOperation,
    ) -> Result<Value, RpcErrorObject> {
        match self.actor.execute(operation).await {
            Ok(ActorResult::SiteAuth(entries)) => to_value(entries),
            Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => Err(actor_error(error)),
        }
    }

    async fn queue_id_operation(
        &self,
        params: Option<Value>,
        action: QueueAction,
    ) -> Result<Value, RpcErrorObject> {
        let params = parse_params::<IdParams>(params)?;
        if matches!(action, QueueAction::Stop) {
            validate_queue_stop(&params.id)?;
        }
        let operation = match action {
            QueueAction::Delete => ActorOperation::DeleteQueue {
                queue_id: params.id,
            },
            QueueAction::Start => ActorOperation::StartQueue {
                queue_id: params.id,
            },
            QueueAction::Stop => ActorOperation::StopQueue {
                queue_id: params.id,
            },
        };
        self.execute_unit(operation).await
    }

    async fn group_id_operation(
        &self,
        params: Option<Value>,
        action: GroupAction,
    ) -> Result<Value, RpcErrorObject> {
        let params = parse_params::<IdParams>(params)?;
        let operation = match action {
            GroupAction::Pause => ActorOperation::PauseGroup {
                group_id: params.id,
            },
            GroupAction::Resume => ActorOperation::ResumeGroup {
                group_id: params.id,
            },
        };
        self.execute_unit(operation).await
    }

    /// Doctor 动态探测：daemon 自己的目录在前、调用方追加的目录在后，按路径去重后并发真实写入；
    /// 同时运行已解析到路径的外部组件。
    async fn doctor_probe(
        &self,
        params: fluxdown_protocol::DiagnosticsProbeParams,
    ) -> fluxdown_protocol::DiagnosticsProbeResult {
        let mut targets = self
            .events
            .inspect(|snapshot| crate::doctor_probe::daemon_targets(snapshot, &self.data_dir));
        targets.extend(params.extra_dirs);
        let components = crate::doctor_probe::component_paths(&self.db, &self.data_dir).await;
        let (storage, components) = tokio::join!(
            crate::doctor_probe::probe_storage(crate::doctor_probe::dedupe_targets(targets)),
            crate::doctor_probe::probe_components(components, &self.data_dir),
        );
        fluxdown_protocol::DiagnosticsProbeResult {
            storage,
            components,
        }
    }

    /// 演示模式守卫：仅放行指定 URL（所有任务 / 任务组创建入口共用）。
    fn demo_guard(&self, url: &str) -> Result<(), RpcErrorObject> {
        if demo_allows(self.demo_url.as_deref(), url) {
            Ok(())
        } else {
            Err(invalid_argument(
                "url",
                "demo mode: only the designated demo file can be downloaded",
            ))
        }
    }

    /// 演示模式下整体禁用的入口（RSS 自动下载、外部附件等会绕过 URL 守卫）。
    fn demo_forbid(&self, what: &str) -> Result<(), RpcErrorObject> {
        if self.demo_url.is_some() {
            Err(unsupported_error(&format!("demo mode: {what} is disabled")))
        } else {
            Ok(())
        }
    }

    fn group_spec(&self, request: CreateGroupRequest) -> CreateGroupSpec {
        let base_save_dir = if request.save_dir.trim().is_empty() {
            self.events.inspect(|snapshot| {
                snapshot
                    .config
                    .values
                    .get("default_save_dir")
                    .filter(|value| !value.trim().is_empty())
                    .cloned()
                    .unwrap_or_else(fluxdown_engine::user_dirs::download_dir_or_cwd)
            })
        } else {
            request.save_dir
        };
        CreateGroupSpec {
            source_url: request.source_url,
            group_name: request.group_name,
            base_save_dir,
            queue_id: request.queue_id,
            segments: request.segments,
            cookies: request.cookies,
            referrer: request.referrer,
            user_agent: request.user_agent,
            proxy_url: request.proxy_url,
            extra_headers: request.extra_headers,
            ignore_tls_errors: request.ignore_tls_errors,
            start_paused: request.start_paused,
            browser_source: request.browser_source.and_then(|source| {
                fluxdown_engine::model::BrowserSource::from_urls(
                    source.page_url.as_deref(),
                    source.first_url.as_deref(),
                )
            }),
            items: request
                .items
                .into_iter()
                .map(|item| GroupItemSpec {
                    resolver_item: item.resolver_item,
                    url: item.url,
                    extra_headers: item.extra_headers,
                    file_name: item.file_name,
                    rel_path: item.rel_path,
                    size: item.size,
                })
                .collect(),
            resolver_plugin_id: request.resolver_plugin_id,
            archive_metadata: request
                .archive_metadata
                .map(fluxdown_engine_protocol::archive_metadata_to_engine),
            category_route: request
                .category_route
                .map(fluxdown_engine_protocol::category_route_to_engine),
        }
    }
}

impl DaemonService {
    async fn rss_boolean_operation(
        &self,
        operation: ActorOperation,
    ) -> Result<Value, RpcErrorObject> {
        match self.actor.execute(operation).await {
            Ok(ActorResult::Boolean(true)) => Ok(json!({ "ok": true })),
            Ok(ActorResult::Boolean(false)) => Err(not_found()),
            Ok(_) => Err(internal_error("unexpected actor result".to_owned())),
            Err(error) => Err(actor_error(error)),
        }
    }
}

#[cfg(feature = "plugins")]
impl DaemonService {
    fn plugin_manager(
        &self,
    ) -> Result<&Arc<fluxdown_engine::plugin::PluginManager>, RpcErrorObject> {
        self.plugin_manager
            .as_ref()
            .ok_or_else(|| unsupported_error("plugin manager is unavailable"))
    }

    async fn list_plugins(&self) -> Result<Vec<fluxdown_protocol::PluginDto>, RpcErrorObject> {
        Ok(fluxdown_engine_protocol::plugin_list_to_dtos(
            self.plugin_manager()?.list().await,
        ))
    }

    async fn publish_plugins(&self) -> Result<(), RpcErrorObject> {
        let plugins = self.list_plugins().await?;
        self.events
            .publish(fluxdown_protocol::DaemonEvent::PluginsChanged(plugins));
        Ok(())
    }

    async fn market_client(&self) -> Result<fluxdown_engine::plugin::MarketClient, RpcErrorObject> {
        let config = self
            .db
            .get_all_config()
            .await
            .map_err(|error| internal_error(format!("{error:#}")))?;
        let sources = fluxdown_engine::plugin::MarketClient::source_config(&config);
        let proxy = fluxdown_engine::proxy_config::ProxyConfig::from_config_map(&config);
        fluxdown_engine::plugin::MarketClient::new(
            self.plugin_manager()?.clone(),
            self.db.clone(),
            sources,
            &proxy,
        )
        .map_err(|error| market_error(&error))
    }

    async fn plugin_missing_components(&self, identity: &str) -> Vec<String> {
        let Some(manager) = self.plugin_manager.as_ref() else {
            return Vec::new();
        };
        let permissions = manager.permissions_of(identity).await;
        fluxdown_engine::plugin::dependencies::missing_components(
            &self.db,
            &self.data_dir,
            &permissions,
        )
        .await
    }
}

#[cfg(feature = "components")]
impl DaemonService {
    async fn component_status(
        &self,
        component: fluxdown_protocol::ComponentKind,
    ) -> fluxdown_protocol::ComponentStatusDto {
        match component {
            fluxdown_protocol::ComponentKind::Ffmpeg => {
                fluxdown_protocol::ComponentStatusDto::Ffmpeg(
                    fluxdown_engine_protocol::ffmpeg_status_to_dto(
                        fluxdown_engine::components::ffmpeg_status(&self.db, &self.data_dir).await,
                    ),
                )
            }
            fluxdown_protocol::ComponentKind::Ytdlp => {
                fluxdown_protocol::ComponentStatusDto::Ytdlp(
                    fluxdown_engine_protocol::ytdlp_status_to_dto(
                        fluxdown_engine::components::ytdlp_status(&self.db, &self.data_dir).await,
                    ),
                )
            }
        }
    }

    async fn component_versions(
        &self,
        component: fluxdown_protocol::ComponentKind,
    ) -> Result<fluxdown_protocol::ComponentVersions, RpcErrorObject> {
        match component {
            fluxdown_protocol::ComponentKind::Ffmpeg => {
                fluxdown_engine::components::list_versions(&self.db, &self.egress)
                    .await
                    .map(fluxdown_engine_protocol::ffmpeg_versions_to_dto)
                    .map_err(|error| internal_error(error.to_string()))
            }
            fluxdown_protocol::ComponentKind::Ytdlp => {
                fluxdown_engine::components::list_ytdlp_versions(&self.db, &self.egress)
                    .await
                    .map(fluxdown_engine_protocol::ytdlp_versions_to_dto)
                    .map_err(|error| internal_error(error.to_string()))
            }
        }
    }

    async fn install_component(
        &self,
        component: fluxdown_protocol::ComponentKind,
        version: Option<String>,
    ) -> Result<Value, RpcErrorObject> {
        let flag = self.component_install_flag(component);
        if flag.swap(true, Ordering::SeqCst) {
            return Err(conflict_error("component install already in progress"));
        }
        let _guard = ComponentInstallGuard::new(
            flag,
            crate::event_hub::DaemonEngineEventSink(self.events.clone()),
        );
        let component_name = component_name(component);
        let progress_events = self.events.clone();
        let progress = move |downloaded: u64, total: u64| {
            progress_events.publish(fluxdown_protocol::DaemonEvent::Engine(
                fluxdown_protocol::WsServerMsg::ComponentProgress {
                    component: component_name.to_owned(),
                    downloaded_bytes: i64::try_from(downloaded).unwrap_or(i64::MAX),
                    total_bytes: i64::try_from(total).unwrap_or(i64::MAX),
                },
            ));
        };
        let outcome = match component {
            fluxdown_protocol::ComponentKind::Ffmpeg => {
                fluxdown_engine::components::install_ffmpeg(
                    &self.db,
                    &self.data_dir,
                    &self.egress,
                    version.as_deref(),
                    &progress,
                )
                .await
                .map(|_| ())
            }
            fluxdown_protocol::ComponentKind::Ytdlp => fluxdown_engine::components::install_ytdlp(
                &self.db,
                &self.data_dir,
                &self.egress,
                version.as_deref(),
                &progress,
            )
            .await
            .map(|_| ()),
        };
        match outcome {
            Ok(()) => {
                self.events.publish(fluxdown_protocol::DaemonEvent::Engine(
                    fluxdown_protocol::WsServerMsg::ComponentResult {
                        component: component_name.to_owned(),
                        ok: true,
                        message: "installed".to_owned(),
                    },
                ));
                self.publish_component_statuses().await;
                Ok(json!({ "ok": true }))
            }
            Err(error) => {
                self.events.publish(fluxdown_protocol::DaemonEvent::Engine(
                    fluxdown_protocol::WsServerMsg::ComponentResult {
                        component: component_name.to_owned(),
                        ok: false,
                        message: error.to_string(),
                    },
                ));
                self.publish_component_statuses().await;
                Err(internal_error(error.to_string()))
            }
        }
    }

    async fn uninstall_component(
        &self,
        component: fluxdown_protocol::ComponentKind,
    ) -> Result<Value, RpcErrorObject> {
        if self
            .component_install_flag(component)
            .load(Ordering::SeqCst)
        {
            return Err(conflict_error("component install is in progress"));
        }
        match component {
            fluxdown_protocol::ComponentKind::Ffmpeg => {
                fluxdown_engine::components::uninstall_ffmpeg(&self.db, &self.data_dir).await
            }
            fluxdown_protocol::ComponentKind::Ytdlp => {
                fluxdown_engine::components::uninstall_ytdlp(&self.db, &self.data_dir).await
            }
        }
        .map_err(|error| internal_error(error.to_string()))?;
        self.publish_component_statuses().await;
        Ok(json!({ "ok": true }))
    }

    fn component_install_flag(&self, component: fluxdown_protocol::ComponentKind) -> &AtomicBool {
        match component {
            fluxdown_protocol::ComponentKind::Ffmpeg => &self.ffmpeg_installing,
            fluxdown_protocol::ComponentKind::Ytdlp => &self.ytdlp_installing,
        }
    }

    async fn publish_component_statuses(&self) {
        let statuses = vec![
            self.component_status(fluxdown_protocol::ComponentKind::Ffmpeg)
                .await,
            self.component_status(fluxdown_protocol::ComponentKind::Ytdlp)
                .await,
        ];
        self.events
            .publish(fluxdown_protocol::DaemonEvent::ComponentsChanged(statuses));
    }
}

#[cfg(feature = "components")]
struct ComponentInstallGuard<'a> {
    flag: &'a AtomicBool,
    sink: crate::event_hub::DaemonEngineEventSink,
}

/// 安装期间计为本机仍在工作：完成后关机会等它，手机据此保活。
#[cfg(feature = "components")]
impl<'a> ComponentInstallGuard<'a> {
    fn new(flag: &'a AtomicBool, sink: crate::event_hub::DaemonEngineEventSink) -> Self {
        use fluxdown_engine::events::{EngineEvent, EventSink as _};
        sink.emit(EngineEvent::LocalWorkChanged { active: true });
        Self { flag, sink }
    }
}

#[cfg(feature = "components")]
impl Drop for ComponentInstallGuard<'_> {
    fn drop(&mut self) {
        use fluxdown_engine::events::{EngineEvent, EventSink as _};
        self.sink
            .emit(EngineEvent::LocalWorkChanged { active: false });
        self.flag.store(false, Ordering::SeqCst);
    }
}

#[cfg(feature = "components")]
fn component_name(component: fluxdown_protocol::ComponentKind) -> &'static str {
    match component {
        fluxdown_protocol::ComponentKind::Ffmpeg => "ffmpeg",
        fluxdown_protocol::ComponentKind::Ytdlp => "ytdlp",
    }
}

impl DaemonService {
    async fn runtime_stats(&self) -> fluxdown_protocol::DaemonRuntimeStatsDto {
        let (save_dir, active_tasks, pending_tasks, stats) = self.events.inspect(|snapshot| {
            let save_dir = crate::disk_free::stats_save_dir(
                snapshot
                    .config
                    .values
                    .get("default_save_dir")
                    .map(String::as_str),
            );
            let active = snapshot
                .tasks
                .iter()
                .filter(|task| matches!(task.status, 1 | 5))
                .count();
            let pending = snapshot
                .tasks
                .iter()
                .filter(|task| task.status == 0)
                .count();
            (save_dir, active, pending, snapshot.runtime_stats.clone())
        });
        fluxdown_protocol::DaemonRuntimeStatsDto {
            active_tasks: u32::try_from(active_tasks).unwrap_or(u32::MAX),
            pending_tasks: u32::try_from(pending_tasks).unwrap_or(u32::MAX),
            total_download_bps: stats.total_download_bps,
            retry_pending_tasks: stats.retry_pending_tasks,
            local_work_count: stats.local_work_count,
            download_policy_epoch: stats.download_policy_epoch,
            total_upload_bps: stats.total_upload_bps,
            disk_free_bytes: fluxdown_engine::disk_space::available_space_checked(
                std::path::PathBuf::from(&save_dir),
            )
            .await,
            save_dir,
        }
    }

    async fn list_directories(
        &self,
        requested_path: String,
    ) -> Result<fluxdown_protocol::FsListResponse, RpcErrorObject> {
        let base = if requested_path.trim().is_empty() {
            let (configured, fallback) = self.events.inspect(|snapshot| {
                (
                    snapshot
                        .config
                        .values
                        .get("default_save_dir")
                        .cloned()
                        .unwrap_or_default(),
                    snapshot.runtime_stats.save_dir.clone(),
                )
            });
            if configured.trim().is_empty() {
                fallback
            } else {
                configured
            }
        } else {
            requested_path
        };
        let base_path = std::path::Path::new(&base);
        let parent = base_path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| path.to_string_lossy().into_owned());
        let mut dirs = Vec::new();
        // 受限用户（NAS 套件）浏览到未授权目录时 EACCES：不整体失败，返回
        // `denied=true` 让 UI 提示授权，parent 仍可用以继续导航。
        let mut denied = false;
        match tokio::fs::read_dir(base_path).await {
            Ok(mut entries) => {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let Ok(file_type) = entry.file_type().await else {
                        continue;
                    };
                    if !file_type.is_dir() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') {
                        continue;
                    }
                    dirs.push(fluxdown_protocol::FsEntry {
                        name,
                        path: entry.path().to_string_lossy().into_owned(),
                    });
                }
            }
            Err(e) => denied = e.kind() == std::io::ErrorKind::PermissionDenied,
        }
        dirs.sort_by_key(|entry| entry.name.to_lowercase());
        Ok(fluxdown_protocol::FsListResponse {
            path: base,
            parent,
            dirs,
            denied,
        })
    }
}

#[cfg(feature = "plugins")]
fn resolve_source_response(
    outcome: fluxdown_engine::plugin::resolve_source::SourceResolveOutcome,
) -> fluxdown_protocol::ResolveSourceResponse {
    use fluxdown_engine::plugin::resolve_source::{SourceResolveOutcome, Unsupported};
    use fluxdown_protocol::{ResolveSourceResponse, ResolveSourceUnsupported};
    match outcome {
        SourceResolveOutcome::Unmatched => ResolveSourceResponse::default(),
        SourceResolveOutcome::Resolved { plugin_id, source } => ResolveSourceResponse {
            matched: true,
            plugin_id,
            url: source.url,
            audio_url: source.audio_url,
            file_name: source.file_name,
            total_bytes: source.total_bytes,
            cookies: source.cookies,
            referrer: source.referrer,
            user_agent: source.user_agent,
            headers: source.headers,
            unsupported: None,
            error: String::new(),
        },
        SourceResolveOutcome::Unsupported { plugin_id, reason } => ResolveSourceResponse {
            matched: true,
            plugin_id,
            unsupported: Some(match reason {
                Unsupported::Manifest => ResolveSourceUnsupported::Manifest,
                Unsupported::Ephemeral => ResolveSourceUnsupported::Ephemeral,
                Unsupported::Request => ResolveSourceUnsupported::Request,
                Unsupported::Segmented => ResolveSourceUnsupported::Segmented,
            }),
            ..ResolveSourceResponse::default()
        },
        SourceResolveOutcome::Failed { plugin_id, error } => ResolveSourceResponse {
            matched: true,
            plugin_id,
            error: if error.is_empty() {
                "plugin resolve failed".to_owned()
            } else {
                error
            },
            ..ResolveSourceResponse::default()
        },
    }
}

#[cfg(feature = "plugins")]
fn manifest_item_to_preview_dto(
    item: fluxdown_engine::model::ManifestItemInfo,
) -> fluxdown_protocol::PreviewItemDto {
    fluxdown_protocol::PreviewItemDto {
        id: item.id,
        name: item.name,
        path: item.path,
        size: item.size,
        variants: item
            .variants
            .into_iter()
            .map(|variant| fluxdown_protocol::PreviewVariantDto {
                id: variant.id,
                label: variant.label,
                size: variant.size,
            })
            .collect(),
    }
}

#[derive(Default, Deserialize)]
struct FsListParams {
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DefaultFileExistsParams {
    file_name: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RssSourceIdParams {
    source_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RssPageParams {
    source_id: String,
    #[serde(default)]
    offset: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RssReorderParams {
    source_ids: Vec<String>,
}

fn check_local_headers(
    provider: &str,
    proxy: &str,
    cookies: &str,
    ua: &str,
) -> Result<(), RpcErrorObject> {
    if fluxdown_engine::subscription_local::is_local(provider.trim())
        && !(proxy.is_empty() && cookies.is_empty() && ua.is_empty())
    {
        return Err(invalid_argument(
            "subscription",
            "directory subscriptions use host network settings",
        ));
    }
    Ok(())
}
fn sync_only(params: &Option<Value>) -> bool {
    params
        .as_ref()
        .and_then(|v| v.get("syncOnly"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn subscription_error(message: String) -> RpcErrorObject {
    match message.as_str() {
        "remoteExpired"
        | "remoteChallengeExpired"
        | "sftpHostKeyRequired"
        | "sftpHostKeyChanged"
        | "remoteAuth"
        | "remoteConnection"
        | "remoteProxyAuth"
        | "remoteTls"
        | "remoteChanged"
        | "remoteUnsafe"
        | "remoteLimit"
        | "remoteTimeout"
        | "folderRemounted"
        | "folderVolumeUnsupported" => {
            invalid_argument(&format!("subscription.{message}"), &message)
        }
        _ => invalid_argument("subscription", &message),
    }
}
fn subscription_session(params: &Option<Value>, local: bool) -> String {
    if !local {
        return String::new();
    }
    params
        .as_ref()
        .and_then(|p| p.get("_subscriptionSession"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn preview_finding(
    failure: fluxdown_engine::rss::PreviewFailure,
) -> fluxdown_protocol::download_diagnostics::Finding {
    use fluxdown_engine::rss::PreviewFailure;
    use fluxdown_protocol::download_diagnostics::{http_failure, network_failure, preview_failure};
    match failure {
        PreviewFailure::Network(tag) => {
            network_failure(tag).unwrap_or_else(|| preview_failure("feedUnknown"))
        }
        PreviewFailure::Http(status) => http_failure(status),
        PreviewFailure::Missing => preview_failure("feedMissing"),
        PreviewFailure::Invalid => preview_failure("feedInvalid"),
        PreviewFailure::Unsupported => preview_failure("feedUnsupported"),
        PreviewFailure::Limit => preview_failure("feedLimit"),
        PreviewFailure::Unsafe => preview_failure("feedUnsafe"),
        PreviewFailure::Unknown => preview_failure("feedUnknown"),
    }
}

fn preview_filter(p: &Value) -> fluxdown_engine::rss::filter::CompiledRule {
    use fluxdown_engine::rss::filter::{CompiledRule, FilterRule};
    CompiledRule::new(&FilterRule {
        include: p["includePattern"].as_str().unwrap_or_default().into(),
        exclude: p["excludePattern"].as_str().unwrap_or_default().into(),
        use_regex: p["useRegex"].as_bool().unwrap_or_default(),
        smart_episode: p["smartEpisode"].as_bool().unwrap_or_default(),
        size_min_bytes: p["sizeMinBytes"].as_i64().unwrap_or_default(),
        size_max_bytes: p["sizeMaxBytes"].as_i64().unwrap_or_default(),
    })
}

fn preview_items(
    items: Vec<fluxdown_engine::model::RssItemInfo>,
    filter: Option<fluxdown_engine::rss::filter::CompiledRule>,
) -> Vec<fluxdown_protocol::RssItemDto> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|item| {
            filter.as_ref().is_none_or(|rule| {
                matches!(
                    rule.evaluate(&item.title, item.enclosure_length, &mut seen),
                    fluxdown_engine::rss::filter::Verdict::Accept { .. }
                )
            })
        })
        .map(fluxdown_engine_protocol::rss_item_info_to_dto)
        .collect()
}

fn rss_write_params(
    params: Option<Value>,
) -> Result<(fluxdown_protocol::RssSourceDto, Option<i32>), RpcErrorObject> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct WriteParams {
        #[serde(flatten)]
        source: fluxdown_protocol::RssSourceDto,
        synced_position: Option<i32>,
    }
    let write = parse_params::<WriteParams>(params)?;
    if write.synced_position.is_some_and(|position| position < 0) {
        return Err(invalid_argument("syncedPosition", "negative RSS position"));
    }
    Ok((write.source, write.synced_position))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RssImageParams {
    source_id: String,
    guid: String,
    index: u8,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RssItemActionParams {
    source_id: String,
    #[serde(default)]
    guid: String,
    guids: Option<Vec<String>>,
    action: String,
}

#[cfg(feature = "plugins")]
#[derive(Deserialize)]
struct PluginIdentityParams {
    identity: String,
}

#[cfg(feature = "plugins")]
#[derive(Deserialize)]
struct PluginEnabledParams {
    identity: String,
    enabled: bool,
}

#[cfg(feature = "plugins")]
#[derive(Deserialize)]
struct PluginSettingsParams {
    identity: String,
    entries: HashMap<String, String>,
    #[serde(default)]
    lenient: bool,
}

#[cfg(feature = "plugins")]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginInstallParams {
    blob_id: String,
}

#[cfg(feature = "plugins")]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskIdParams {
    task_id: String,
}

#[derive(Deserialize)]
struct IdParams {
    #[serde(alias = "taskId", alias = "queueId", alias = "groupId")]
    id: String,
}

#[derive(Deserialize)]
struct GetTaskParams {
    #[serde(flatten)]
    task: IdParams,
    /// File actions need the saved artifact path, not live progress.
    #[serde(default)]
    persisted: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestartFileParams {
    #[serde(alias = "taskId", alias = "queueId", alias = "groupId")]
    id: String,
    #[serde(default)]
    recreate_if_present: bool,
    /// 不能原地重启时，主机在同一次操作里按它新建；缺省时只删除，由调用方接着新建。
    recreate: Option<Box<DaemonCreateTaskParams>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameParams {
    task_id: String,
    file_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteParams {
    #[serde(alias = "taskId", alias = "groupId")]
    id: String,
    #[serde(default)]
    delete_files: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedLimitsParams {
    task_id: String,
    ratio_limit_milli: i64,
    post_ratio_limit_milli: i64,
    seed_time_limit_minutes: i64,
    inactive_time_limit_minutes: i64,
    upload_limit_bps: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateQueueParams {
    queue_id: String,
    #[serde(flatten)]
    request: CreateQueueRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueScheduleParams {
    queue_id: String,
    enabled: bool,
    #[serde(default)]
    start_time: String,
    #[serde(default)]
    stop_time: String,
    #[serde(default)]
    days: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueOrderParams {
    queue_id: String,
    task_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MoveTaskParams {
    task_id: String,
    #[serde(default)]
    queue_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskEditInfoParams {
    #[serde(flatten)]
    task: IdParams,
    #[serde(default)]
    browser_source_only: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyTestParams {
    proxy_type: String,
    host: String,
    port: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

enum QueueAction {
    Delete,
    Start,
    Stop,
}
enum GroupAction {
    Pause,
    Resume,
}

/// 按链接站点键（与引擎 `apply_site_auth` 同一 `site_key`）查已保存凭据；非 http(s)
/// 链接、无匹配或凭据表损坏都返回 `None`。
fn match_site_auth(store_json: &str, url: &str) -> Option<SiteAuthCredentialDto> {
    let site = fluxdown_engine::site_auth::site_key(url.trim())?;
    let credential = fluxdown_engine::site_auth::parse_store(store_json).remove(&site)?;
    Some(SiteAuthCredentialDto {
        site,
        user: credential.user,
        pass: credential.pass,
    })
}

fn parse_params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, RpcErrorObject> {
    let Some(params) = params else {
        return Err(invalid_argument("params", "params are required"));
    };
    serde_json::from_value(params).map_err(|error| invalid_argument("params", &error.to_string()))
}

fn parse_optional_params<T: DeserializeOwned + Default>(
    params: Option<Value>,
) -> Result<T, RpcErrorObject> {
    params.map_or_else(
        || Ok(T::default()),
        |value| {
            serde_json::from_value(value)
                .map_err(|error| invalid_argument("params", &error.to_string()))
        },
    )
}

/// `daemon.task.list`：无分页参数时取全部（超过单页上限即拒绝，避免一次返回整张大表）；
/// 带 `limit` / `cursor` 时按 `taskId` 升序分页。调用方以「行数不足 `limit`」判断末页，所以
/// 装不进单帧的应答只能拒绝，不能截短。
fn list_tasks(
    snapshot: &fluxdown_protocol::DaemonSnapshot,
    params: &fluxdown_protocol::TaskListParams,
) -> Result<Vec<fluxdown_protocol::TaskDto>, RpcErrorObject> {
    let max = fluxdown_protocol::TASK_PAGE_MAX_LIMIT;
    if params.cursor.is_none() && params.limit.is_none() {
        if snapshot.tasks.len() > max {
            return Err(invalid_argument(
                "limit",
                &format!(
                    "{} tasks exceed the {max}-task list cap; page with {{cursor, limit}}",
                    snapshot.tasks.len()
                ),
            ));
        }
        if fluxdown_protocol::task_rows_within(&snapshot.tasks, TASK_LIST_BYTE_BUDGET)
            < snapshot.tasks.len()
        {
            return Err(task_list_too_large());
        }
        return Ok(snapshot.tasks.clone());
    }
    let limit = params
        .limit
        .map_or(max, |limit| usize::try_from(limit).unwrap_or(max))
        .clamp(1, max);
    let (tasks, next) =
        snapshot.projected_task_page(params.cursor.as_deref(), limit, TASK_LIST_BYTE_BUDGET);
    if (next.is_some() && tasks.len() < limit)
        || (tasks.len() == 1
            && fluxdown_protocol::task_rows_within(&tasks, TASK_LIST_BYTE_BUDGET) == 0)
    {
        return Err(task_list_too_large());
    }
    Ok(tasks)
}

/// `daemon.task.list` 应答里任务行的字节上限：接收端单帧上限，留出 JSON-RPC 信封。
const TASK_LIST_BYTE_BUDGET: usize = fluxdown_protocol::MAX_INBOUND_RPC_MESSAGE_BYTES - 64 * 1024;

fn task_list_too_large() -> RpcErrorObject {
    invalid_argument(
        "limit",
        "these tasks do not fit in one reply; page with a smaller {cursor, limit}",
    )
}

fn to_value(value: impl serde::Serialize) -> Result<Value, RpcErrorObject> {
    serde_json::to_value(value).map_err(|error| internal_error(error.to_string()))
}

/// `daemon.task.createMany` 参数的结构校验（不含演示模式守卫）。
fn validate_create_tasks(params: &DaemonCreateTasksParams) -> Result<(), RpcErrorObject> {
    if params.batch_id.is_empty() || params.batch_id.len() > CREATE_TASKS_BATCH_ID_MAX_LEN {
        return Err(invalid_argument(
            "batchId",
            "batchId must be 1..=128 bytes long",
        ));
    }
    if params.items.is_empty() || params.items.len() > CREATE_TASKS_MAX_ITEMS {
        return Err(invalid_argument(
            "items",
            "items must contain 1..=512 entries",
        ));
    }
    let common = &params.common;
    for (field, value) in [
        ("common.url", &common.url),
        ("common.fileName", &common.file_name),
        ("common.checksum", &common.checksum),
    ] {
        if !value.is_empty() {
            return Err(invalid_argument(
                field,
                "this field is decided per item and must be empty in common",
            ));
        }
    }
    if common
        .torrent_b64
        .as_deref()
        .is_some_and(|value| !value.is_empty())
    {
        return Err(invalid_argument(
            "common.torrentB64",
            "torrent files are not supported by daemon.task.createMany",
        ));
    }
    if common
        .audio_url
        .as_deref()
        .is_some_and(|value| !value.is_empty())
    {
        return Err(invalid_argument(
            "common.audioUrl",
            "audio tracks are not supported by daemon.task.createMany",
        ));
    }
    if common.method.is_some() || common.body.is_some() {
        return Err(invalid_argument(
            "common.method",
            "custom method / body are not supported by daemon.task.createMany",
        ));
    }
    if let Some(index) = params
        .items
        .iter()
        .position(|item| item.url.trim().is_empty())
    {
        return Err(invalid_argument(
            "items",
            &format!("items[{index}].url must not be empty"),
        ));
    }
    Ok(())
}

fn actor_error(error: ActorCallError) -> RpcErrorObject {
    match error {
        ActorCallError::Unavailable => RpcErrorObject::application(
            error.to_string(),
            RpcErrorData::new(ApplicationErrorCode::Unavailable, true),
        ),
        ActorCallError::Operation(ActorError::InvalidArgument(message))
            if message == "remoteExpired" =>
        {
            subscription_error(message)
        }
        ActorCallError::Operation(ActorError::InvalidArgument(message)) => {
            invalid_argument("params", &message)
        }
        ActorCallError::Operation(ActorError::Operation(message)) => internal_error(message),
        ActorCallError::Operation(ActorError::RevisionConflict { current }) => {
            RpcErrorObject::application(
                "config revision conflict",
                RpcErrorData {
                    revision: Some(current),
                    ..RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                },
            )
        }
        ActorCallError::Operation(ActorError::NotFound) => not_found(),
        ActorCallError::Operation(ActorError::Conflict(message)) => RpcErrorObject::application(
            message,
            RpcErrorData::new(ApplicationErrorCode::Conflict, false),
        ),
        ActorCallError::Operation(error @ ActorError::TaskFileClearPending) => {
            RpcErrorObject::application(
                error.to_string(),
                RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                    .with_reason(fluxdown_protocol::ErrorReason::TaskFileClearPending),
            )
        }
        ActorCallError::Operation(error @ ActorError::ChangeUrlCredentialOrigin) => {
            RpcErrorObject::application(
                error.to_string(),
                RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                    .with_reason(fluxdown_protocol::ErrorReason::ChangeUrlCredentialOrigin),
            )
        }
        ActorCallError::Operation(error @ ActorError::ChangeUrlCheckpoint) => {
            RpcErrorObject::application(
                error.to_string(),
                RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                    .with_reason(fluxdown_protocol::ErrorReason::ChangeUrlCheckpoint),
            )
        }
        ActorCallError::Operation(error @ ActorError::OfflinePublicationBusy) => {
            RpcErrorObject::application(
                error.to_string(),
                RpcErrorData::new(ApplicationErrorCode::Conflict, true)
                    .with_reason(fluxdown_protocol::ErrorReason::OfflinePublicationBusy),
            )
        }
        ActorCallError::Operation(error @ ActorError::OfflineTaskBusy) => {
            RpcErrorObject::application(
                error.to_string(),
                RpcErrorData::new(ApplicationErrorCode::Conflict, true)
                    .with_reason(fluxdown_protocol::ErrorReason::OfflineTaskBusy),
            )
        }
        ActorCallError::Operation(error @ ActorError::OfflineTargetChanged) => {
            RpcErrorObject::application(
                error.to_string(),
                RpcErrorData::new(ApplicationErrorCode::Conflict, true)
                    .with_reason(fluxdown_protocol::ErrorReason::OfflineTargetChanged),
            )
        }
        ActorCallError::Operation(ActorError::BrowserRequestRequired) => {
            RpcErrorObject::application(
                fluxdown_engine::error::POST_ONLY_RESUME_MESSAGE,
                RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                    .with_reason(fluxdown_protocol::ErrorReason::BrowserRequestRequired),
            )
        }
        ActorCallError::Operation(error @ ActorError::TaskRestartTimeout) => {
            RpcErrorObject::application(
                error.to_string(),
                RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                    .with_reason(fluxdown_protocol::ErrorReason::TaskRestartTimeout),
            )
        }
        ActorCallError::Operation(ActorError::TaskStateConflict(message)) => {
            RpcErrorObject::application(
                message,
                RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                    .with_reason(fluxdown_protocol::ErrorReason::TaskStateConflict),
            )
        }
        ActorCallError::Operation(ActorError::TaskFilesKept { in_use, message }) => {
            let reason = if in_use {
                fluxdown_protocol::ErrorReason::TaskFilesInUse
            } else {
                fluxdown_protocol::ErrorReason::TaskFilesNotDeleted
            };
            RpcErrorObject::application(
                message,
                RpcErrorData::new(ApplicationErrorCode::Internal, false).with_reason(reason),
            )
        }
    }
}

fn require_local_agent(is_local_agent: bool) -> Result<(), RpcErrorObject> {
    if is_local_agent {
        Ok(())
    } else {
        Err(RpcErrorObject::application(
            "this method is restricted to the local agent",
            RpcErrorData::new(ApplicationErrorCode::Unauthorized, false),
        ))
    }
}

fn validate_recording_headers(params: &DaemonCreateTaskParams) -> Result<(), RpcErrorObject> {
    if params.request.headers.as_ref().is_some_and(|headers| {
        headers.keys().any(|name| {
            name.trim().eq_ignore_ascii_case("range")
                || name.trim().eq_ignore_ascii_case("if-range")
        })
    }) {
        return Err(invalid_argument(
            "headers",
            "HTTP-FLV recording does not support Range or If-Range",
        ));
    }
    Ok(())
}

fn invalid_argument(field: &str, message: &str) -> RpcErrorObject {
    RpcErrorObject::application(
        message,
        RpcErrorData {
            field: Some(field.to_owned()),
            ..RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        },
    )
}

const ALWAYS_RUNNING_QUEUE: &str = "the main queue always runs and cannot be stopped or scheduled";

/// 主队列恒运行（`is_always_running_queue`）：停止请求显式拒绝，不让客户端以为已生效。
fn validate_queue_stop(queue_id: &str) -> Result<(), RpcErrorObject> {
    if fluxdown_engine::model::is_always_running_queue(queue_id) {
        return Err(invalid_argument("queueId", ALWAYS_RUNNING_QUEUE));
    }
    Ok(())
}

/// 主队列不可定时；只放行「关闭且无时刻」这一等价于现状的空操作，
/// 兼容仍对每个队列都提交一次定时的旧客户端保存流程。
fn validate_queue_schedule(params: &QueueScheduleParams) -> Result<(), RpcErrorObject> {
    let sets_schedule =
        params.enabled || !params.start_time.is_empty() || !params.stop_time.is_empty();
    if sets_schedule && fluxdown_engine::model::is_always_running_queue(&params.queue_id) {
        return Err(invalid_argument("queueId", ALWAYS_RUNNING_QUEUE));
    }
    Ok(())
}

/// 插件包 / 插件目录校验失败：记录完整原因，客户端按细分原因展示。
#[cfg(feature = "plugins")]
fn plugin_package_error(
    field: Option<&str>,
    error: &fluxdown_engine::plugin::PluginError,
) -> RpcErrorObject {
    fluxdown_engine::log_warn!("[plugin] {error}");
    let mut data = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        .with_reason(fluxdown_protocol::ErrorReason::PluginPackageInvalid);
    data.field = field.map(str::to_owned);
    data.plugin_detail = fluxdown_engine::model::PluginFailureDiagnostic::from_error(error)
        .map(fluxdown_engine_protocol::plugin_failure_detail_to_dto);
    RpcErrorObject::application("invalid plugin package", data)
}

/// 市场索引 / 插件下载失败：按失败性质给出错误码与细分原因，并记录完整原因。
#[cfg(feature = "plugins")]
fn market_error(error: &fluxdown_engine::plugin::MarketError) -> RpcErrorObject {
    use fluxdown_engine::plugin::MarketError;
    use fluxdown_protocol::ErrorReason;
    let (code, retryable, reason) = match error {
        MarketError::Network(_) => (
            ApplicationErrorCode::Unavailable,
            true,
            ErrorReason::MarketUnreachable,
        ),
        MarketError::IndexParse(_) | MarketError::IndexTooLarge => (
            ApplicationErrorCode::Unavailable,
            false,
            ErrorReason::MarketIndexInvalid,
        ),
        MarketError::SequenceRollback { .. } => (
            ApplicationErrorCode::Conflict,
            false,
            ErrorReason::MarketIndexRollback,
        ),
        MarketError::NotFound(_) => (
            ApplicationErrorCode::NotFound,
            false,
            ErrorReason::PluginNotInMarket,
        ),
        MarketError::Yanked(_) => (
            ApplicationErrorCode::Conflict,
            false,
            ErrorReason::PluginYanked,
        ),
        MarketError::VersionChanged { .. } => (
            ApplicationErrorCode::Conflict,
            false,
            ErrorReason::MarketVersionChanged,
        ),
        MarketError::AllMirrorsFailed | MarketError::HashMismatch { .. } => (
            ApplicationErrorCode::Unavailable,
            true,
            ErrorReason::PluginDownloadFailed,
        ),
        MarketError::TooLarge => (
            ApplicationErrorCode::InvalidArgument,
            false,
            ErrorReason::PluginPackageTooLarge,
        ),
        MarketError::Plugin(error) => return plugin_package_error(None, error),
        // 无细分原因：UI 正常路径不会走到（私有来源的插件不显示公开更新），退回「冲突」通用文案。
        MarketError::PrivateSource(_) => {
            let message = error.to_string();
            fluxdown_engine::log_warn!("[plugin-market] {message}");
            return RpcErrorObject::application(
                message,
                RpcErrorData::new(ApplicationErrorCode::Conflict, false),
            );
        }
    };
    let message = error.to_string();
    fluxdown_engine::log_warn!("[plugin-market] {message}");
    RpcErrorObject::application(
        message,
        RpcErrorData::new(code, retryable).with_reason(reason),
    )
}

fn not_found() -> RpcErrorObject {
    RpcErrorObject::application(
        "not found",
        RpcErrorData::new(ApplicationErrorCode::NotFound, false),
    )
}

pub(crate) fn internal_error(message: String) -> RpcErrorObject {
    RpcErrorObject::application(
        message,
        RpcErrorData::new(ApplicationErrorCode::Internal, false),
    )
}

fn conflict_error(message: &str) -> RpcErrorObject {
    RpcErrorObject::application(
        message,
        RpcErrorData::new(ApplicationErrorCode::Conflict, false),
    )
}

fn unsupported_error(message: &str) -> RpcErrorObject {
    RpcErrorObject::application(
        message,
        RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
    )
}

/// 常驻插件宿主的 RPC 处理（视图会话 / 命令 / invoke）。以子模块形式放置，以便直接复用
/// 本文件的私有辅助函数；本文件的 `call_inner` 只负责分发。
#[cfg(feature = "plugins")]
#[path = "plugin_host_rpc.rs"]
mod plugin_host_rpc;

/// BT 防吸血 RPC（`daemon.bt.guard.*`）。同样作为子模块编译。
#[cfg(feature = "bt")]
#[path = "bt_guard_rpc.rs"]
mod bt_guard_rpc;

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{ApplicationErrorCode, DaemonCreateTasksParams, RpcErrorData};
    use serde_json::{Value, json};

    use super::{
        DaemonService, QueueScheduleParams, match_site_auth, validate_create_tasks,
        validate_queue_schedule, validate_queue_stop,
    };

    /// 调用方以「行数不足 `limit`」判断末页：装不进单帧的列表必须拒绝，截短会悄悄丢任务。
    #[test]
    fn task_list_refuses_replies_that_exceed_one_frame() {
        let task = |id: usize| {
            serde_json::from_value::<fluxdown_protocol::TaskDto>(json!({
                "taskId": format!("t{id:02}"),
                "url": format!("data:image/png;base64,{}", "A".repeat(1_000_000)),
                "fileName": "a.png", "saveDir": "/d", "status": 3,
                "downloadedBytes": 1, "totalBytes": 1, "createdAt": "1",
            }))
            .unwrap()
        };
        let mut snapshot = fluxdown_protocol::DaemonSnapshot {
            tasks: (0..40).map(task).collect(),
            ..Default::default()
        };
        let list = |snapshot: &fluxdown_protocol::DaemonSnapshot, limit, cursor: Option<&str>| {
            super::list_tasks(
                snapshot,
                &fluxdown_protocol::TaskListParams {
                    cursor: cursor.map(str::to_owned),
                    limit,
                },
            )
        };
        for limit in [None, Some(5_000), Some(40)] {
            let error = list(&snapshot, limit, None).unwrap_err();
            let data = error.data.unwrap();
            assert_eq!(data.code, ApplicationErrorCode::InvalidArgument);
            assert_eq!(data.field.as_deref(), Some("limit"));
        }
        assert_eq!(list(&snapshot, Some(20), None).unwrap().len(), 20);
        assert_eq!(list(&snapshot, Some(20), Some("t29")).unwrap().len(), 10);
        let mut oversized = fluxdown_protocol::DaemonSnapshot {
            tasks: vec![task(0)],
            ..Default::default()
        };
        oversized.tasks[0].url = "a".repeat(super::TASK_LIST_BYTE_BUDGET);
        assert!(list(&oversized, Some(1), None).is_err());
        // 装得进单帧的大应答照旧整份返回，不受翻页用的较小预算影响。
        snapshot.tasks.truncate(30);
        assert_eq!(list(&snapshot, None, None).unwrap().len(), 30);
        assert_eq!(list(&snapshot, Some(5_000), None).unwrap().len(), 30);
    }

    #[test]
    fn remote_folder_failures_keep_their_own_field() {
        for code in [
            "remoteAuth",
            "remoteConnection",
            "remoteProxyAuth",
            "remoteTls",
        ] {
            let error = super::subscription_error(code.into());
            assert_eq!(
                serde_json::to_value(error.data).expect("serialize failure"),
                json!({
                    "code": "invalidArgument",
                    "retryable": false,
                    "field": format!("subscription.{code}"),
                })
            );
        }
    }

    #[test]
    fn recording_range_headers_report_invalid_argument_before_creation() {
        for name in ["rAnGe", "IF-RANGE", " If-Range "] {
            let params = serde_json::from_value(json!({
                "request": {"url": "https://example.test/live", "headers": {(name): "bytes=5-"}}
            }))
            .expect("valid creation envelope");
            let error = super::validate_recording_headers(&params).expect_err("partial stream");
            assert_eq!(
                serde_json::to_value(error.data).expect("serialize rejection"),
                json!({"code": "invalidArgument", "retryable": false, "field": "headers"})
            );
        }
    }

    #[test]
    fn change_url_rejections_keep_distinct_rpc_causes() {
        use super::{ActorCallError, ActorError, actor_error};

        for (error, message, reason) in [
            (
                ActorError::ChangeUrlCredentialOrigin,
                "credential-origin-mismatch",
                "changeUrlCredentialOrigin",
            ),
            (
                ActorError::ChangeUrlCheckpoint,
                "checkpoint-unsupported",
                "changeUrlCheckpoint",
            ),
        ] {
            let response = actor_error(ActorCallError::Operation(error));
            assert_eq!(response.message, message);
            assert_eq!(
                serde_json::to_value(response.data).expect("serialize conflict details"),
                json!({"code": "conflict", "retryable": false, "reason": reason})
            );
        }
    }

    #[test]
    fn rss_preview_failure_is_scoped_and_has_no_task_or_server_text() {
        use fluxdown_engine::rss::PreviewFailure;
        use fluxdown_protocol::download_diagnostics::preview_guidance;
        for (evidence, code, step) in [
            (PreviewFailure::Missing, "feedMissing", "feedMissing"),
            (PreviewFailure::Invalid, "feedInvalid", "feedInvalid"),
            (PreviewFailure::Unsafe, "feedUnsafe", "feedUnsafe"),
            (PreviewFailure::Http(403), "http403", "previewHttp403"),
            (PreviewFailure::Http(503), "httpStatus", "previewHttpServer"),
            (PreviewFailure::Network("dns"), "netDns", "previewNetwork"),
            (
                PreviewFailure::Network("secret"),
                "feedUnknown",
                "feedUnknown",
            ),
        ] {
            let finding = super::preview_finding(evidence);
            assert_eq!(preview_guidance(&finding), (code, step));
            assert!(!serde_json::to_string(&finding).unwrap().contains("secret"));
        }
    }

    #[test]
    fn rss_order_only_uses_explicit_synced_position() {
        let legacy = json!({"url": "https://feed.test", "position": 0});
        assert_eq!(super::rss_write_params(Some(legacy)).unwrap().1, None);
        for position in [0, 7] {
            let params = json!({"url": "https://feed.test", "syncedPosition": position});
            assert_eq!(
                super::rss_write_params(Some(params)).unwrap().1,
                Some(position)
            );
        }
        let invalid = json!({"url": "https://feed.test", "syncedPosition": -1});
        assert!(super::rss_write_params(Some(invalid)).is_err());
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn plugin_failure_details_keep_diagnosis_without_paths_or_credentials() {
        use fluxdown_engine::plugin::PluginError;
        use fluxdown_protocol::{PluginFailureDetail as Detail, RpcErrorObject};

        let missing = PluginError::LoadFailed("包内缺少文件 'dist/入口.js'".to_owned());
        let response = super::plugin_package_error(Some("blobId"), &missing);
        assert_eq!(
            response.data.and_then(|data| data.plugin_detail),
            Some(Detail::MissingFile {
                path: "dist/入口.js".to_owned(),
            })
        );

        let thrown = PluginError::CompileFailed(
            "unlabeled-secret\n    at eval_script:1:23\n/private/user folder/test.js".to_owned(),
        );
        let response = super::plugin_package_error(Some("identity"), &thrown);
        let wire = serde_json::to_value(&response).expect("serialize plugin error");
        assert_eq!(
            wire,
            json!({
                "code": fluxdown_protocol::APPLICATION_ERROR_CODE,
                "message": "invalid plugin package",
                "data": {
                    "code": "invalidArgument",
                    "retryable": false,
                    "field": "identity",
                    "reason": "pluginPackageInvalid",
                    "pluginDetail": { "kind": "scriptCompileFailedAt", "line": 1, "column": 23 }
                }
            })
        );
        let decoded: RpcErrorObject =
            serde_json::from_value(wire).expect("deserialize plugin error");
        assert_eq!(decoded, response);

        for path in [
            "/private/user folder/test.js",
            r"C:\Users\test.js",
            r"\\nas\share\test.js",
        ] {
            let failed = PluginError::LoadFailed(format!("包内缺少文件 '{path}'"));
            let response = super::plugin_package_error(Some("identity"), &failed);
            assert_eq!(
                response.data.and_then(|data| data.plugin_detail),
                Some(Detail::LoadFailed)
            );
        }
    }

    #[cfg(feature = "plugins")]
    #[test]
    fn manifest_validation_reports_categories_without_echoing_input() {
        use fluxdown_engine::plugin::{MarketError, PluginError, PluginManifest};
        use fluxdown_protocol::PluginFailureDetail as Detail;

        let cases = [
            ("{", Detail::ManifestJsonInvalid),
            (r#"{"private-field": 1}"#, Detail::ManifestUnknownField),
            (
                r#"{"identity":"private-value","name":"Test","version":"1.0.0"}"#,
                Detail::ManifestIdentityInvalid,
            ),
            (
                r#"{"identity":"test@example","name":"Test","version":"private-value"}"#,
                Detail::ManifestVersionInvalid,
            ),
            (
                r#"{"identity":"test@example","name":"Test","version":"1.0.0","permissions":["private-value"]}"#,
                Detail::ManifestUnknownPermission,
            ),
            (
                r#"{"identity":"test@example","name":"Test","version":"1.0.0","auth":{"entry":"auth.js"}}"#,
                Detail::ManifestAuthPermissionMissing,
            ),
        ];
        for (input, expected) in cases {
            let error = PluginManifest::parse(input.as_bytes())
                .and_then(|manifest| manifest.validate())
                .expect_err("invalid manifest");
            let response = super::market_error(&MarketError::Plugin(error));
            assert_eq!(response.message, "invalid plugin package");
            let data = response.data.expect("application error data");
            assert_eq!(data.field, None);
            assert_eq!(data.plugin_detail, Some(expected));
        }

        let error = PluginError::ManifestInvalid("zip 打开失败: /private/package.zip".to_owned());
        let response = super::plugin_package_error(Some("blobId"), &error);
        assert_eq!(response.message, "invalid plugin package");
        assert_eq!(response.data.and_then(|data| data.plugin_detail), None);

        for (error, expected) in [
            (
                PluginError::ManifestInvalid(
                    "读取 manifest 失败: /private/manifest.json".to_owned(),
                ),
                Some(Detail::ManifestUnreadable),
            ),
            (
                PluginError::NotDevPlugin("private-identity".to_owned()),
                Some(Detail::NotDevPlugin),
            ),
            (
                PluginError::Runtime("private-runtime-error".to_owned()),
                None,
            ),
        ] {
            let response = super::plugin_package_error(Some("identity"), &error);
            assert_eq!(response.message, "invalid plugin package");
            assert_eq!(response.data.and_then(|data| data.plugin_detail), expected);
        }
    }

    fn schedule(queue_id: &str, enabled: bool, start: &str, stop: &str) -> QueueScheduleParams {
        QueueScheduleParams {
            queue_id: queue_id.to_owned(),
            enabled,
            start_time: start.to_owned(),
            stop_time: stop.to_owned(),
            days: 127,
        }
    }

    /// 主队列恒运行：停止与任何实际定时都按 `queueId` 参数错误拒绝；只放行等价于
    /// 现状的「关闭且无时刻」（旧客户端保存每个队列都会提交一次定时）。其他队列不受限。
    #[test]
    fn main_queue_rejects_stop_and_schedule_requests() {
        let rejected_field = |result: Result<(), super::RpcErrorObject>| {
            let data = result
                .expect_err("must be rejected")
                .data
                .expect("application error data");
            assert_eq!(data.code, ApplicationErrorCode::InvalidArgument);
            data.field
        };
        assert_eq!(
            rejected_field(validate_queue_stop("main")).as_deref(),
            Some("queueId")
        );
        for params in [
            schedule("main", true, "08:00", ""),
            schedule("main", false, "", "23:00"),
            schedule("main", true, "", ""),
        ] {
            assert_eq!(
                rejected_field(validate_queue_schedule(&params)).as_deref(),
                Some("queueId")
            );
        }
        assert!(validate_queue_schedule(&schedule("main", false, "", "")).is_ok());
        assert!(validate_queue_stop("later").is_ok());
        assert!(validate_queue_schedule(&schedule("later", true, "08:00", "23:00")).is_ok());
    }

    /// 删除被拒（任务已保留）：按是否被占用给出不同 reason，message 保留系统原因。
    #[test]
    fn kept_task_deletion_maps_to_file_reasons() {
        let reason = |in_use: bool| {
            let error = super::actor_error(super::ActorCallError::Operation(
                super::ActorError::TaskFilesKept {
                    in_use,
                    message: "task kept: os error 32".to_owned(),
                },
            ));
            assert_eq!(error.message, "task kept: os error 32");
            let data = error.data.expect("application error data");
            assert!(!data.retryable);
            data.reason
        };
        assert_eq!(
            reason(true),
            Some(fluxdown_protocol::ErrorReason::TaskFilesInUse)
        );
        assert_eq!(
            reason(false),
            Some(fluxdown_protocol::ErrorReason::TaskFilesNotDeleted)
        );
    }

    fn create_many(edit: impl FnOnce(&mut Value)) -> DaemonCreateTasksParams {
        let mut value = json!({
            "batchId": "batch-1",
            "common": { "url": "", "startPaused": true },
            "items": [{ "url": "http://example.test/a.bin" }],
        });
        edit(&mut value);
        serde_json::from_value(value).expect("createMany params deserialize")
    }

    /// 违规参数必须是 `InvalidArgument`，`field` 指向违规字段。
    fn rejected_field(params: &DaemonCreateTasksParams) -> Option<String> {
        let error = validate_create_tasks(params).expect_err("params must be rejected");
        let data = error.data.expect("application error data");
        assert_eq!(data.code, ApplicationErrorCode::InvalidArgument);
        data.field
    }

    #[test]
    fn create_many_accepts_boundary_batch_ids_and_item_counts() {
        assert!(validate_create_tasks(&create_many(|_| {})).is_ok());
        let longest = "b".repeat(fluxdown_protocol::CREATE_TASKS_BATCH_ID_MAX_LEN);
        assert!(validate_create_tasks(&create_many(|v| v["batchId"] = json!(longest))).is_ok());
        let full = vec![json!({ "url": "http://example.test/a.bin" }); 512];
        assert!(validate_create_tasks(&create_many(|v| v["items"] = json!(full))).is_ok());
    }

    #[test]
    fn create_many_rejects_invalid_batch_id_and_item_counts() {
        assert_eq!(
            rejected_field(&create_many(|v| v["batchId"] = json!(""))).as_deref(),
            Some("batchId")
        );
        let too_long = "b".repeat(fluxdown_protocol::CREATE_TASKS_BATCH_ID_MAX_LEN + 1);
        assert_eq!(
            rejected_field(&create_many(|v| v["batchId"] = json!(too_long))).as_deref(),
            Some("batchId")
        );
        assert_eq!(
            rejected_field(&create_many(|v| v["items"] = json!([]))).as_deref(),
            Some("items")
        );
        let overfull = vec![json!({ "url": "http://example.test/a.bin" }); 513];
        assert_eq!(
            rejected_field(&create_many(|v| v["items"] = json!(overfull))).as_deref(),
            Some("items")
        );
        assert_eq!(
            rejected_field(&create_many(|v| v["items"] = json!([{ "url": "  " }]))).as_deref(),
            Some("items")
        );
    }

    #[test]
    fn create_many_rejects_per_item_and_unsupported_common_fields() {
        for (pointer, value, field) in [
            ("/common/url", json!("http://example.test/x"), "common.url"),
            ("/common/fileName", json!("x.bin"), "common.fileName"),
            ("/common/checksum", json!("md5=aa"), "common.checksum"),
            ("/common/torrentB64", json!("AAAA"), "common.torrentB64"),
            (
                "/common/audioUrl",
                json!("http://example.test/a"),
                "common.audioUrl",
            ),
            ("/common/method", json!("POST"), "common.method"),
            (
                "/common/body",
                json!({ "kind": "formData", "fields": {} }),
                "common.method",
            ),
        ] {
            let params = create_many(|v| {
                if let Some(common) = v.get_mut("common").and_then(Value::as_object_mut) {
                    common.insert(pointer.trim_start_matches("/common/").to_owned(), value);
                }
            });
            assert_eq!(rejected_field(&params).as_deref(), Some(field), "{pointer}");
        }
    }

    #[test]
    fn site_auth_match_uses_engine_site_key_including_non_default_port() {
        let store = r#"{"https://example.com":{"user":"u","pass":"p"},"https://example.com:8443":{"user":"alt","pass":"q"}}"#;
        let matched = match_site_auth(store, "https://EXAMPLE.com/files/a.bin?x=1")
            .expect("default port matches bare host");
        assert_eq!(
            (
                matched.site.as_str(),
                matched.user.as_str(),
                matched.pass.as_str()
            ),
            ("https://example.com", "u", "p")
        );
        let alt = match_site_auth(store, "https://example.com:8443/a.bin")
            .expect("explicit non-default port matches host:port");
        assert_eq!(alt.user, "alt");
        assert!(match_site_auth(store, "https://other.example.com/a.bin").is_none());
        assert!(
            match_site_auth(store, "http://example.com/a.bin").is_none(),
            "https 凭据不得套用到同 host 的 http 请求"
        );
        assert!(match_site_auth(store, "magnet:?xt=urn:btih:abc").is_none());
        assert!(match_site_auth("not json", "https://example.com/a.bin").is_none());
    }

    #[tokio::test]
    async fn persisted_task_read_uses_the_committed_path_without_changing_default_task_reads() {
        use fluxdown_protocol::{DaemonSnapshot, method};
        use std::sync::Arc;

        let dir = std::env::temp_dir().join(format!("fluxdown_task_read_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let db = fluxdown_engine::db::Db::open(&dir).await.unwrap();
        db.insert_task(
            "artifact",
            "https://example.com/a",
            "file.bin",
            "/moved",
            1,
            0,
            "",
            "",
            "",
            3,
        )
        .await
        .unwrap();
        let mut projected = db.load_task_by_id("artifact").await.unwrap().unwrap();
        projected.save_dir = "/original".to_owned();
        let events = crate::event_hub::DaemonEventHub::new(
            DaemonSnapshot {
                tasks: vec![fluxdown_engine_protocol::task_info_to_dto(projected)],
                ..DaemonSnapshot::default()
            },
            32,
        );
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let blobs = Arc::new(
            crate::blob_store::BlobStore::open(dir.join("blobs"))
                .await
                .unwrap(),
        );
        let service = DaemonService::new(
            crate::service_hello("task-read-test", Vec::new()),
            events,
            selections,
            blobs,
            crate::actor::DaemonActorHandle::disconnected(),
            db,
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        let read = |params| {
            service.call_inner(
                "task-read-test",
                true,
                method::DAEMON_TASK_GET,
                Some(params),
            )
        };
        let persisted = read(json!({"taskId": "artifact", "persisted": true}))
            .await
            .unwrap();
        assert_eq!(persisted["saveDir"], "/moved");
        let default = read(json!({"id": "artifact"})).await.unwrap();
        assert_eq!(default["saveDir"], "/original");
        service.db.close().await;
        drop(service);
        tokio::fs::remove_dir_all(dir)
            .await
            .expect("remove task read directory");
    }

    #[tokio::test]
    async fn aria2_options_preview_is_read_only_and_preserves_omitted_settings() {
        use fluxdown_protocol::{DaemonConfigSnapshot, DaemonSnapshot, method};

        let dir = std::env::temp_dir().join(format!("fluxdown_aria2_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create directory");
        let db = fluxdown_engine::db::Db::open(&dir)
            .await
            .expect("open database");
        db.init_default_config("/tmp").await.expect("seed config");
        let config = DaemonConfigSnapshot {
            revision: 7,
            values: std::collections::BTreeMap::from([
                ("default_segments".into(), "12".into()),
                ("global_user_agent".into(), "custom-agent".into()),
            ]),
        };
        let events = crate::event_hub::DaemonEventHub::new(
            DaemonSnapshot {
                config: config.clone(),
                ..Default::default()
            },
            32,
        );
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let blobs = std::sync::Arc::new(
            crate::blob_store::BlobStore::open(dir.join("blobs"))
                .await
                .expect("open blobs"),
        );
        let service = DaemonService::new(
            crate::service_hello("aria2-test", Vec::new()),
            events.clone(),
            selections,
            blobs,
            crate::actor::DaemonActorHandle::disconnected(),
            db,
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        let exported = service
            .call_inner(
                "aria2-test",
                true,
                method::DAEMON_CONFIG_ARIA2_OPTIONS,
                Some(json!({})),
            )
            .await
            .expect("export");
        assert!(exported["text"].as_str().unwrap().contains("split=12"));
        assert_eq!(exported["revision"], 7);
        let preview = service
            .call_inner(
                "aria2-test",
                true,
                method::DAEMON_CONFIG_ARIA2_OPTIONS,
                Some(json!({"text": "max-overall-download-limit=2M"})),
            )
            .await
            .expect("preview");
        assert_eq!(preview["values"], json!({"speed_limit_bytes": "2097152"}));
        assert!(
            preview["text"]
                .as_str()
                .unwrap()
                .contains("user-agent=custom-agent")
        );
        assert_eq!(events.inspect(|snapshot| snapshot.config.clone()), config);
        let error = service
            .call_inner(
                "aria2-test",
                true,
                method::DAEMON_CONFIG_ARIA2_OPTIONS,
                Some(json!({"text": "split=8\nrpc-secret=secret"})),
            )
            .await
            .expect("validation diagnostics cross the gateway as result data");
        assert!(
            error["error"].as_str().unwrap().contains("line 2:"),
            "{error}"
        );
        assert_eq!(
            error["values"],
            json!({}),
            "invalid draft must not yield a partial patch"
        );
        assert_eq!(events.inspect(|snapshot| snapshot.config.clone()), config);
        service.db.close().await;
        drop(service);
        tokio::fs::remove_dir_all(dir)
            .await
            .expect("remove directory");
    }

    #[tokio::test]
    async fn torrent_create_returns_committed_task_if_blob_cleanup_fails() {
        use crate::actor::{ActorOperation, ActorResult, DaemonActorHandle, DaemonCommand};
        use crate::blob_store::{BlobError, BlobKind, BlobStore};
        use fluxdown_protocol::method;

        let dir =
            std::env::temp_dir().join(format!("fluxdown_torrent_receipt_{}", uuid::Uuid::new_v4()));
        let blobs = std::sync::Arc::new(
            BlobStore::open(dir.join("blobs"))
                .await
                .expect("open blobs"),
        );
        let bytes = b"torrent bytes reach the actor before cleanup";
        let blob_id = blobs
            .put(BlobKind::Torrent, bytes)
            .await
            .expect("stage torrent");
        let blob_path = tokio::fs::read_dir(dir.join("blobs"))
            .await
            .expect("blob directory")
            .next_entry()
            .await
            .expect("read staged entry")
            .expect("staged file")
            .path();
        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 16);
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let (actor, mut commands) = DaemonActorHandle::test_channel();
        let service = DaemonService::new(
            crate::service_hello("torrent-receipt-test", Vec::new()),
            events,
            selections,
            blobs.clone(),
            actor,
            fluxdown_engine::db::Db::connect("sqlite::memory:")
                .await
                .expect("open database"),
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        let create = service.call_inner(
            "torrent-receipt-test",
            true,
            method::DAEMON_TASK_CREATE,
            Some(json!({
                "request": {"url": "torrent-file://chosen.torrent"},
                "torrentBlobId": blob_id,
            })),
        );
        let commit = async {
            let command = tokio::time::timeout(std::time::Duration::from_secs(3), commands.recv())
                .await
                .expect("bounded actor request")
                .expect("create command");
            let DaemonCommand::Execute {
                operation: ActorOperation::CreateTask(task),
                ack,
            } = command
            else {
                panic!("expected a torrent create");
            };
            assert_eq!(task.torrent_file_bytes.as_slice(), bytes);
            tokio::fs::remove_file(&blob_path)
                .await
                .expect("remove staged file");
            tokio::fs::create_dir(&blob_path)
                .await
                .expect("make blob path impossible to unlink as a file");
            assert!(
                ack.send(Ok(ActorResult::Created("committed-torrent".into())))
                    .is_ok()
            );
        };
        let (response, ()) = tokio::join!(create, commit);
        assert_eq!(
            response.expect("cleanup failure must not replace the task receipt"),
            json!({"taskId": "committed-torrent", "created": true}),
        );
        assert!(matches!(
            blobs.read(&blob_id, BlobKind::Torrent).await,
            Err(BlobError::NotFound)
        ));
        tokio::fs::remove_dir_all(dir).await.expect("test cleanup");
    }

    #[tokio::test]
    async fn restart_file_hands_the_replacement_to_the_actor() {
        use crate::actor::{
            ActorOperation, ActorResult, DaemonActorHandle, DaemonCommand, RestartFallback,
        };
        use fluxdown_protocol::method;

        let dir = std::env::temp_dir().join(format!("fluxdown_restart_{}", uuid::Uuid::new_v4()));
        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 16);
        let (actor, mut commands) = DaemonActorHandle::test_channel();
        let service = DaemonService::new(
            crate::service_hello("restart-test", Vec::new()),
            events.clone(),
            crate::selection::DaemonSelection::new(events),
            std::sync::Arc::new(
                crate::blob_store::BlobStore::open(dir.join("blobs"))
                    .await
                    .expect("open blobs"),
            ),
            actor,
            fluxdown_engine::db::Db::connect("sqlite::memory:")
                .await
                .expect("open database"),
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        let restart = service.call_inner(
            "restart-test",
            true,
            method::DAEMON_TASK_RESTART_FILE,
            Some(json!({
                "taskId": "old",
                "recreateIfPresent": true,
                "recreate": {
                    "request": {"url": "https://example.test/a.bin", "fileName": "a.bin"},
                    "freshDownload": true,
                    "nameIsHint": true,
                },
            })),
        );
        let commit = async {
            let command = tokio::time::timeout(std::time::Duration::from_secs(3), commands.recv())
                .await
                .expect("bounded actor request")
                .expect("restart command");
            let DaemonCommand::Execute {
                operation:
                    ActorOperation::RestartMissingFile {
                        task_id,
                        fallback: RestartFallback::Replace(task),
                    },
                ack,
            } = command
            else {
                panic!("expected a replacement");
            };
            assert_eq!(task_id, "old");
            assert_eq!(task.request.url, "https://example.test/a.bin");
            assert_eq!(task.request.file_name, "a.bin");
            assert!(task.fresh_download && task.name_is_hint);
            assert!(ack.send(Ok(ActorResult::Created("new".into()))).is_ok());
        };
        let (response, ()) = tokio::join!(restart, commit);
        assert_eq!(
            response.expect("replacement receipt"),
            json!({"taskId": "new"})
        );
        tokio::fs::remove_dir_all(dir).await.expect("test cleanup");
    }

    #[tokio::test]
    async fn redownload_projection_preserves_name_intent_without_loading_credentials() {
        use fluxdown_engine::db::NewTaskRow;
        use fluxdown_engine::model::BrowserSource;
        use fluxdown_protocol::method;

        let dir =
            std::env::temp_dir().join(format!("fluxdown_browser_source_{}", uuid::Uuid::new_v4()));
        let db = fluxdown_engine::db::Db::connect("sqlite::memory:")
            .await
            .expect("open database");
        let page_url = "https://example.test/downloads";
        let first_url = "https://example.test/downloads/start";
        let source = BrowserSource::from_urls(Some(page_url), Some(first_url)).expect("source");
        let mut row = NewTaskRow::default();
        row.id = "failed";
        row.url = "https://example.test/signed.bin";
        row.status = 4;
        row.browser_source = Some(&source);
        row.file_name = "Browser hint.bin";
        row.extra_headers_json = "invalid stored headers";
        let mut explicit = NewTaskRow::default();
        explicit.id = "explicit";
        explicit.url = "https://example.test/chosen.bin";
        explicit.file_name = "Chosen name.bin";
        explicit.name_explicit = true;
        explicit.extra_headers_json = "invalid stored headers";
        db.insert_new_tasks(&[row, explicit], None)
            .await
            .expect("insert task");
        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 32);
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let blobs = std::sync::Arc::new(
            crate::blob_store::BlobStore::open(dir.join("blobs"))
                .await
                .expect("open blobs"),
        );
        let service = DaemonService::new(
            crate::service_hello("browser-source-test", Vec::new()),
            events,
            selections,
            blobs,
            crate::actor::DaemonActorHandle::disconnected(),
            db,
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        for (task_id, expected) in [
            (
                "failed",
                json!({
                    "browserSource": {"pageUrl": page_url, "firstUrl": first_url},
                    "nameExplicit": false,
                    "hlsHint": false,
                    "currentHlsUrl": null,
                }),
            ),
            (
                "explicit",
                json!({"browserSource": null, "nameExplicit": true, "hlsHint": false, "currentHlsUrl": null}),
            ),
        ] {
            let projection = service
                .call_inner(
                    "browser-source-test",
                    true,
                    method::DAEMON_TASK_EDIT_INFO,
                    Some(json!({"taskId": task_id, "browserSourceOnly": true})),
                )
                .await
                .expect("recreation metadata must not depend on stored request settings");
            assert_eq!(projection, expected);
        }
        drop(service);
        tokio::fs::remove_dir_all(dir)
            .await
            .expect("remove directory");
    }

    #[tokio::test]
    async fn proxy_route_explains_draft_rules() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_proxy_route_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create proxy route dir");
        let db = fluxdown_engine::db::Db::open(&dir)
            .await
            .expect("open proxy route db");
        db.init_default_config("/tmp")
            .await
            .expect("seed proxy route config");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let blobs = std::sync::Arc::new(
            crate::blob_store::BlobStore::open(dir.join("blobs"))
                .await
                .expect("open proxy route blobs"),
        );
        let service = DaemonService::new(
            crate::service_hello("proxy-route-test", Vec::new()),
            events,
            selections,
            blobs,
            crate::actor::DaemonActorHandle::disconnected(),
            db,
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        let call = |params: Value| {
            let service = &service;
            async move {
                service
                    .call_inner(
                        "proxy-route-test",
                        true,
                        fluxdown_protocol::method::DAEMON_CONFIG_PROXY_ROUTE,
                        Some(params),
                    )
                    .await
                    .expect("proxyRoute call")
            }
        };

        let hit = call(json!({
            "url": "https://x.github.com/a",
            "rules": r#"[{"id":"a","match":"domain","pattern":"github.com","action":"direct"}]"#,
        }))
        .await;
        assert_eq!(hit["matched"]["index"], json!(0), "{hit}");
        assert_eq!(hit["reason"], json!("direct"), "{hit}");
        assert_eq!(hit["issues"], json!([]), "{hit}");

        let miss = call(json!({"url": "https://other.test", "rules": "[]"})).await;
        assert!(miss["matched"].is_null(), "{miss}");
        assert_eq!(miss["reason"], json!("modeNone"), "{miss}");

        let bad = call(json!({
            "rules": r#"[{"id":"a","match":"regex","pattern":"(","action":"direct"}]"#,
        }))
        .await;
        assert_eq!(bad["issues"][0]["field"], json!("pattern"), "{bad}");
        assert_eq!(bad["issues"][0]["code"], json!("invalidRegex"), "{bad}");
        assert_eq!(bad["reason"], json!(""), "{bad}");

        service.db.close().await;
        drop(service);
        tokio::fs::remove_dir_all(&dir)
            .await
            .expect("remove proxy route dir");
    }

    /// 写出种子的路径来自客户端：不是种子的内容不写，不是种子的已有文件不覆盖。
    #[cfg(feature = "bt")]
    #[tokio::test]
    async fn torrent_output_never_replaces_other_files() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("fluxdown_torrent_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let content = dir.join("data.bin");
        std::fs::write(&content, b"content")?;
        let torrent = fluxdown_engine::bt_local_seed::build_torrent(&content, &Default::default())
            .await
            .map_err(|error| error.to_string())?;
        let write = async |name: &str, bytes: &[u8]| {
            super::write_torrent_output(&dir.join(name), bytes)
                .await
                .is_ok()
        };

        assert!(!write("new.torrent", b"not a torrent").await);
        assert!(!dir.join("new.torrent").exists());
        assert!(!write("data.bin", &torrent).await);
        assert_eq!(std::fs::read(&content)?, b"content");
        for _ in 0..2 {
            assert!(write("new.torrent", &torrent).await);
        }
        assert_eq!(std::fs::read(dir.join("new.torrent"))?, torrent);
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn every_canonical_daemon_method_reaches_a_real_dispatch_branch() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_dispatch_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create daemon dispatch dir");
        let db = fluxdown_engine::db::Db::open(&dir)
            .await
            .expect("open daemon dispatch db");
        db.init_default_config("/tmp")
            .await
            .expect("seed daemon dispatch config");
        // `daemon.diagnostics.probe` 会真实写入保存目录并运行组件：保存目录指向测试目录，组件
        // 指向测试目录里不可执行的空文件，不碰用户的「下载」目录，也不运行 PATH 里的程序。
        let ffprobe = if cfg!(windows) {
            "ffprobe.exe"
        } else {
            "ffprobe"
        };
        for name in ["ffmpeg", ffprobe, "yt-dlp"] {
            tokio::fs::write(dir.join(name), b"")
                .await
                .expect("create placeholder component");
        }
        for (key, name) in [
            (fluxdown_engine::components::CONFIG_FFMPEG_PATH, "ffmpeg"),
            (fluxdown_engine::components::CONFIG_YTDLP_PATH, "yt-dlp"),
        ] {
            db.set_config(key, &dir.join(name).to_string_lossy())
                .await
                .expect("point component at placeholder");
        }
        let mut snapshot = fluxdown_protocol::DaemonSnapshot::default();
        snapshot.config.values.insert(
            "default_save_dir".to_owned(),
            dir.to_string_lossy().into_owned(),
        );
        let events = crate::event_hub::DaemonEventHub::new(snapshot, 32);
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let blobs = std::sync::Arc::new(
            crate::blob_store::BlobStore::open(dir.join("blobs"))
                .await
                .expect("open daemon dispatch blobs"),
        );
        let service = DaemonService::new(
            crate::service_hello("dispatch-test", Vec::new()),
            events,
            selections,
            blobs,
            crate::actor::DaemonActorHandle::disconnected(),
            db,
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        for method in [
            fluxdown_protocol::method::DAEMON_TASK_OFFLINE_RENEWAL_TARGET,
            fluxdown_protocol::method::DAEMON_TASK_RENEW_OFFLINE,
        ] {
            let error = service
                .call_inner(
                    "unauthorized-offline-renewal",
                    false,
                    method,
                    Some(json!({
                        "taskId": "other-task",
                        "primary": { "url": "https://example.test/f" }
                    })),
                )
                .await
                .expect_err("non-agent peers cannot renew offline delivery");
            assert_eq!(
                error.data.map(|data| data.code),
                Some(ApplicationErrorCode::Unauthorized)
            );
        }

        tokio::fs::write(dir.join("retained.zip"), b"")
            .await
            .expect("create retained file without a task record");
        let mut existence_results = Vec::new();
        for name in ["retained.zip", "missing.zip", "blobs", "./retained.zip"] {
            existence_results.push(
                service
                    .call_inner(
                        "dispatch-test",
                        true,
                        fluxdown_protocol::method::DAEMON_FS_DEFAULT_FILE_EXISTS,
                        Some(json!({ "fileName": name })),
                    )
                    .await,
            );
        }

        for method_name in fluxdown_protocol::method::ALL_METHODS
            .iter()
            .copied()
            .filter(|name| name.starts_with("daemon."))
        {
            let result = service
                .call_inner(
                    "dispatch-test",
                    true,
                    method_name,
                    Some(serde_json::json!({})),
                )
                .await;
            if let Err(error) = result
                && error.data.as_ref().map(|data| data.code)
                    == Some(ApplicationErrorCode::Unsupported)
            {
                assert!(
                    optional_feature_method(method_name),
                    "{method_name} fell through daemon dispatch: {:?}",
                    error.data.unwrap_or_else(|| {
                        RpcErrorData::new(ApplicationErrorCode::Internal, false)
                    })
                );
            }
        }
        service.db.close().await;
        drop(service);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("daemon dispatch test directory removal failed: {error}");
        }
        let existence_results = existence_results
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .expect("default file existence checks");
        assert_eq!(
            existence_results,
            [json!(true), json!(false), json!(false), json!(false)]
        );
    }

    fn optional_feature_method(method_name: &str) -> bool {
        method_name == fluxdown_protocol::method::DAEMON_GROUP_RESOLVE_PREVIEW
            || method_name.starts_with("daemon.community.")
            || method_name.starts_with("daemon.plugin.")
            || method_name.starts_with("daemon.component.")
            || (cfg!(not(feature = "bt"))
                && (method_name.starts_with("daemon.bt.guard.")
                    || method_name == fluxdown_protocol::method::DAEMON_TASK_CREATE_FROM_TORRENT
                    || method_name
                        == fluxdown_protocol::method::DAEMON_TASK_CREATE_FROM_TORRENT_URL))
    }
}

#[cfg(all(test, feature = "plugins"))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod plugin_consent_audit_tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use fluxdown_engine::plugin::PluginManager;
    use fluxdown_engine::plugin::quickjs::QuickJsScriptRuntime;
    use fluxdown_engine::plugin::runtime::{
        BridgeHttpRequest, BridgeHttpResponse, PluginBridge, PluginError, PluginLogLevel,
    };
    use fluxdown_protocol::ApplicationErrorCode;
    use serde_json::{Value, json};

    use super::DaemonService;
    use crate::event_hub::{DaemonEngineEventSink, DaemonEventHub};

    const ID: &str = "acme@demo";

    struct NullBridge;

    #[async_trait::async_trait]
    impl PluginBridge for NullBridge {
        async fn http_request(
            &self,
            _plugin_id: &str,
            _req: BridgeHttpRequest,
        ) -> Result<BridgeHttpResponse, PluginError> {
            Err(PluginError::Runtime("no network in test".to_owned()))
        }
        async fn storage_get(&self, _plugin_id: &str, _key: &str) -> Option<String> {
            None
        }
        async fn storage_set(
            &self,
            _plugin_id: &str,
            _key: &str,
            _value: String,
        ) -> Result<(), PluginError> {
            Ok(())
        }
        fn log(&self, _plugin_id: &str, _level: PluginLogLevel, _message: &str) {}
        fn request_retry(&self, _plugin_id: &str, _task_id: &str, _delay_ms: u64) {}
    }

    struct Fixture {
        service: DaemonService,
        db: fluxdown_engine::db::Db,
        manager: Arc<PluginManager>,
        root: PathBuf,
        base: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.base) {
                eprintln!("plugin test dir removal failed: {error}");
            }
        }
    }

    fn write_plugin(dir: &Path, permissions: &[&str]) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            json!({
                "identity": ID, "name": "Demo", "version": "1.0.0",
                "permissions": permissions,
            })
            .to_string(),
        )
        .unwrap();
    }

    async fn fixture() -> Fixture {
        let base =
            std::env::temp_dir().join(format!("fluxdown-plugin-svc-{}", uuid::Uuid::new_v4()));
        let root = base.join("plugins");
        std::fs::create_dir_all(&root).unwrap();
        let db = fluxdown_engine::db::Db::connect("sqlite::memory:")
            .await
            .unwrap();
        let events = DaemonEventHub::new(Default::default(), 32);
        let manager = Arc::new(PluginManager::new(
            Arc::new(QuickJsScriptRuntime::new(1).unwrap()),
            Arc::new(NullBridge),
            db.clone(),
            root.clone(),
            "1.0.0".to_owned(),
            Arc::new(DaemonEngineEventSink(events.clone())),
        ));
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let blobs = Arc::new(
            crate::blob_store::BlobStore::open(base.join("blobs"))
                .await
                .unwrap(),
        );
        let service = DaemonService::new(
            crate::service_hello("plugin-test", Vec::new()),
            events,
            selections,
            blobs,
            crate::actor::DaemonActorHandle::disconnected(),
            db.clone(),
            base.clone(),
            Some(manager.clone()),
        );
        Fixture {
            service,
            db,
            manager,
            root,
            base,
        }
    }

    async fn call(
        f: &Fixture,
        method: &str,
        params: Value,
    ) -> Result<Value, fluxdown_protocol::RpcErrorObject> {
        f.service
            .call_inner("plugin-test", true, method, Some(params))
            .await
    }

    fn assert_plugin_diagnostic(error: fluxdown_protocol::RpcErrorObject, detail: Value) {
        let wire = serde_json::to_value(error).unwrap();
        assert_eq!(wire["message"], "invalid plugin package");
        assert_eq!(wire["data"]["reason"], "pluginPackageInvalid");
        assert_eq!(wire["data"]["pluginDetail"], detail);
        assert!(!wire.to_string().contains("private-fixture-value"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_dev_rpc_reports_underlying_load_failure() {
        use fluxdown_protocol::method;

        let f = fixture().await;
        let src = f.base.join("src");
        let path = src.join("manifest.json");
        write_plugin(&src, &[]);
        let manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut missing = manifest.clone();
        missing["main"] = json!({"entry": "dist/main.js"});
        std::fs::write(&path, missing.to_string()).unwrap();
        let missing_detail = json!({"kind": "missingFile", "path": "dist/main.js"});
        let params = json!({"dirPath": src});
        let error = call(&f, method::DAEMON_PLUGIN_INSTALL_DEV, params.clone())
            .await
            .unwrap_err();
        assert_plugin_diagnostic(error, missing_detail.clone());

        std::fs::write(&path, manifest.to_string()).unwrap();
        call(&f, method::DAEMON_PLUGIN_INSTALL_DEV, params)
            .await
            .unwrap();

        let mut invalid_identity = manifest.clone();
        invalid_identity["identity"] = json!("private-fixture-value");
        let mut invalid_version = manifest.clone();
        invalid_version["version"] = json!("private-fixture-value");
        let mut unknown_permission = manifest;
        unknown_permission["permissions"] = json!(["private-fixture-value"]);
        let reload = || {
            call(
                &f,
                method::DAEMON_PLUGIN_RELOAD_DEV,
                json!({"identity": ID}),
            )
        };
        for (contents, detail) in [
            (invalid_identity, json!({"kind": "manifestIdentityInvalid"})),
            (invalid_version, json!({"kind": "manifestVersionInvalid"})),
            (
                unknown_permission,
                json!({"kind": "manifestUnknownPermission"}),
            ),
            (missing, missing_detail),
        ] {
            std::fs::write(&path, contents.to_string()).unwrap();
            let error = reload().await.unwrap_err();
            assert_plugin_diagnostic(error, detail);
            assert_eq!(plugin(&f).await["loadStatus"], "Failed");
        }
        std::fs::remove_file(path).unwrap();
        let error = reload().await.unwrap_err();
        assert_plugin_diagnostic(error, json!({"kind": "manifestUnreadable"}));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dev_reload_and_list_redact_the_same_manifest_error() {
        use fluxdown_protocol::method;

        let f = fixture().await;
        let src = f.base.join("dev");
        write_plugin(&src, &[]);
        call(
            &f,
            method::DAEMON_PLUGIN_INSTALL_DEV,
            json!({"dirPath": src}),
        )
        .await
        .unwrap();

        let path = src.join("manifest.json");
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        manifest["private-fixture-value"] = json!(true);
        std::fs::write(path, manifest.to_string()).unwrap();

        let error = call(
            &f,
            method::DAEMON_PLUGIN_RELOAD_DEV,
            json!({"identity": ID}),
        )
        .await
        .unwrap_err();
        let detail = json!({"kind": "manifestUnknownField"});
        assert_plugin_diagnostic(error, detail.clone());

        let list = call(&f, method::DAEMON_PLUGIN_LIST, json!({}))
            .await
            .unwrap();
        let failed = list
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["identity"] == ID)
            .unwrap();
        assert_eq!(failed["loadStatus"], "Failed");
        assert_eq!(failed["loadDetail"], detail);
        assert!(
            failed["loadError"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert!(!list.to_string().contains("private-fixture-value"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_zip_rpc_reports_underlying_load_failure_and_rolls_back() {
        use std::io::{Cursor, Write};

        use fluxdown_protocol::method;
        use zip::write::SimpleFileOptions;

        use crate::blob_store::BlobKind;

        let f = fixture().await;
        let cases = [
            (
                json!({
                    "identity": ID, "name": "Demo", "version": "1.0.0",
                    "resolvers": [{"entry": "resolve.js", "match": {"urls": ["https://example.invalid/*"]}}],
                }),
                None,
                json!({"kind": "missingFile", "path": "resolve.js"}),
            ),
            (
                json!({
                    "identity": ID, "name": "Demo", "version": "1.0.0",
                    "permissions": ["archive"], "contributes": {"archive": "archive.js"},
                }),
                Some(("archive.js", "const private-fixture-value = ;")),
                json!({"kind": "scriptCompileFailedAt", "line": 1}),
            ),
            (
                json!({
                    "identity": ID, "name": "Demo", "version": "1.0.0",
                    "resolvers": [{"entry": "resolve.js", "match": {"urls": ["https://example.invalid/*"]}}],
                }),
                Some(("resolve.js", "const private-fixture-value = ;")),
                json!({"kind": "scriptCompileFailedAt", "line": 1}),
            ),
        ];
        for dev in [false, true] {
            if dev {
                write_plugin(&f.root.join(ID), &[]);
                std::fs::write(f.root.join(ID).join("previous.txt"), b"old package").unwrap();
                let src = f.base.join("dev");
                write_plugin(&src, &[]);
                call(
                    &f,
                    method::DAEMON_PLUGIN_INSTALL_DEV,
                    json!({"dirPath": src}),
                )
                .await
                .unwrap();
            }
            for (manifest, script, detail) in &cases {
                let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
                zip.start_file("manifest.json", SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(manifest.to_string().as_bytes()).unwrap();
                if let Some((entry, source)) = script {
                    zip.start_file(*entry, SimpleFileOptions::default())
                        .unwrap();
                    zip.write_all(source.as_bytes()).unwrap();
                }
                let bytes = zip.finish().unwrap().into_inner();
                let id = f.service.blobs.put(BlobKind::Plugin, &bytes).await.unwrap();
                let error = call(&f, method::DAEMON_PLUGIN_INSTALL, json!({"blobId": id}))
                    .await
                    .unwrap_err();
                let mut detail = detail.clone();
                if script.is_some() {
                    let wire = serde_json::to_value(&error).unwrap();
                    let column = wire["data"]["pluginDetail"]["column"].as_u64().unwrap();
                    assert!(column > 0);
                    detail["column"] = json!(column);
                }
                assert_plugin_diagnostic(error, detail);
                if dev {
                    assert_eq!(
                        std::fs::read(f.root.join(ID).join("previous.txt")).unwrap(),
                        b"old package"
                    );
                    let remaining = plugin(&f).await;
                    assert_eq!(remaining["devMode"], true);
                    assert_eq!(remaining["loadStatus"], "Loaded");
                } else {
                    assert!(!f.root.join(ID).exists());
                    let remaining = call(&f, method::DAEMON_PLUGIN_LIST, json!({}))
                        .await
                        .unwrap();
                    assert_eq!(remaining, json!([]));
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_conflicts_follow_install_and_enable_state_in_events_and_list() {
        use fluxdown_protocol::{DaemonEvent, ServiceEvent, method};

        const BROAD: &str = "broad@test";
        const SCOPED: &str = "scoped@test";
        // Host stars stay in the host: the broad pattern must also span the path.
        const BROAD_PATTERN: &str = "https://*/*/download";
        const SCOPED_PATTERN: &str = "https://x.test/*/download";
        const UPDATED_PATTERN: &str = "https://x.test/new/*/download";

        let f = fixture().await;
        f.manager.load_all().await;
        let install = |identity: &str, version: &str, pattern: &str, permissions: &[&str]| {
            let src = f.base.join(identity).join(version);
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(
                src.join("manifest.json"),
                json!({
                    "identity": identity, "name": identity, "version": version,
                    "permissions": permissions,
                    "resolvers": [{
                        "entry": "resolve.js",
                        "match": { "urls": [pattern] }
                    }]
                })
                .to_string(),
            )
            .unwrap();
            std::fs::write(
                src.join("resolve.js"),
                "globalThis.resolve = async () => ({ url: 'https://x.test/file' });",
            )
            .unwrap();
            json!({ "dirPath": src })
        };
        call(
            &f,
            method::DAEMON_PLUGIN_INSTALL_DEV,
            install(BROAD, "1.0.0", BROAD_PATTERN, &[]),
        )
        .await
        .unwrap();

        for (action, params, version, reason, pending, warning_pattern) in [
            (
                method::DAEMON_PLUGIN_INSTALL_DEV,
                install(SCOPED, "1.0.0", SCOPED_PATTERN, &["tasks"]),
                "1.0.0",
                "ConsentRequired",
                json!(["tasks"]),
                Some(SCOPED_PATTERN),
            ),
            (
                method::DAEMON_PLUGIN_CONSENT,
                json!({ "identity": SCOPED, "permissions": ["tasks"], "networkHosts": [] }),
                "1.0.0",
                "None",
                json!([]),
                Some(SCOPED_PATTERN),
            ),
            (
                method::DAEMON_PLUGIN_SET_ENABLED,
                json!({ "identity": SCOPED, "enabled": false }),
                "1.0.0",
                "Manual",
                json!([]),
                None,
            ),
            (
                method::DAEMON_PLUGIN_INSTALL_DEV,
                install(SCOPED, "2.0.0", UPDATED_PATTERN, &["tasks", "ytdlp"]),
                "2.0.0",
                "Manual",
                json!(["ytdlp"]),
                None,
            ),
            (
                method::DAEMON_PLUGIN_SET_ENABLED,
                json!({ "identity": SCOPED, "enabled": false }),
                "2.0.0",
                "Manual",
                json!(["ytdlp"]),
                None,
            ),
            (
                method::DAEMON_PLUGIN_CONSENT,
                json!({ "identity": SCOPED, "permissions": ["tasks", "ytdlp"], "networkHosts": [] }),
                "2.0.0",
                "Manual",
                json!([]),
                None,
            ),
            (
                method::DAEMON_PLUGIN_SET_ENABLED,
                json!({ "identity": SCOPED, "enabled": true }),
                "2.0.0",
                "None",
                json!([]),
                Some(UPDATED_PATTERN),
            ),
        ] {
            let mut events = f.service.events.subscribe();
            call(&f, action, params).await.unwrap();
            let event_plugins = loop {
                let frame = events
                    .try_recv()
                    .expect("plugin change event after mutation");
                if let ServiceEvent::Daemon(DaemonEvent::PluginsChanged(plugins)) = &frame.event {
                    break serde_json::to_value(plugins).unwrap();
                }
            };
            let list = call(&f, method::DAEMON_PLUGIN_LIST, json!({}))
                .await
                .unwrap();
            assert_eq!(event_plugins, list);
            assert_eq!(list[0]["identity"], BROAD);
            assert_eq!(list[0]["enabled"], true);
            assert_eq!(list[1]["identity"], SCOPED);
            assert_eq!(list[1]["version"], version);
            assert_eq!(list[1]["disabledReason"], reason);
            assert_eq!(list[1]["enabled"], reason == "None");
            assert_eq!(list[1]["consentPending"], pending);
            let route = f
                .manager
                .route_resolver("https://x.test/new/item/download")
                .await
                .expect("broad plugin always matches");
            assert_eq!(route.identity, BROAD);
            assert_eq!(route.choice_pending, reason == "None");
            if let Some(pattern) = warning_pattern {
                assert_eq!(
                    list[0]["resolverUrlConflicts"],
                    json!([{
                        "pattern": BROAD_PATTERN,
                        "otherIdentity": SCOPED,
                        "otherPattern": pattern,
                        "site": "x.test",
                    }])
                );
            } else {
                assert!(list[0].get("resolverUrlConflicts").is_none());
            }
            assert!(list[1].get("resolverUrlConflicts").is_none());
        }
    }

    async fn plugin(f: &Fixture) -> Value {
        let list = call(f, "daemon.plugin.list", json!({})).await.unwrap();
        list.as_array()
            .unwrap()
            .iter()
            .find(|p| p["identity"] == ID)
            .cloned()
            .expect("plugin listed")
    }

    async fn audit_actions(f: &Fixture) -> Vec<String> {
        let out = call(f, "daemon.plugin.audit.list", json!({}))
            .await
            .unwrap();
        out["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["action"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_consent_gates_enable_and_requires_exact_set() {
        let f = fixture().await;
        // 首次加载写入迁移标记；此后安装的插件不再自动获得授权。
        f.manager.load_all().await;
        let src = f.base.join("src");
        write_plugin(&src, &["tasks"]);
        call(&f, "daemon.plugin.installDev", json!({ "dirPath": src }))
            .await
            .unwrap();

        let p = plugin(&f).await;
        assert_eq!(p["consentPending"], json!(["tasks"]));
        assert_eq!(p["disabledReason"], "ConsentRequired");
        assert_eq!(p["enabled"], false);

        let err = call(
            &f,
            "daemon.plugin.setEnabled",
            json!({ "identity": ID, "enabled": true }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.data.as_ref().unwrap().code,
            ApplicationErrorCode::InvalidArgument
        );
        assert!(err.message.contains("consent required"), "{}", err.message);

        let err = call(
            &f,
            "daemon.plugin.consent",
            json!({ "identity": ID, "permissions": ["ytdlp"], "networkHosts": [] }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.data.as_ref().unwrap().code,
            ApplicationErrorCode::InvalidArgument
        );
        assert_eq!(
            err.data.as_ref().unwrap().field.as_deref(),
            Some("permissions")
        );
        assert!(
            err.message
                .contains("consent does not match requested capabilities")
        );
        assert_eq!(plugin(&f).await["disabledReason"], "ConsentRequired");

        call(
            &f,
            "daemon.plugin.consent",
            json!({ "identity": ID, "permissions": ["tasks"], "networkHosts": [] }),
        )
        .await
        .unwrap();
        let p = plugin(&f).await;
        assert_eq!(p["consentPending"], json!([]));
        assert_eq!(p["enabled"], true);
        assert_eq!(p["disabledReason"], "None");

        let raw =
            f.db.get_config(&format!("plugin.{ID}.consent"))
                .await
                .unwrap()
                .expect("consent persisted");
        let record: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(record["source"], "user");
        assert_eq!(record["permissions"], json!(["tasks"]));

        // list 为 id 降序：最新的 consent.granted 在前，install 在后。
        let actions = audit_actions(&f).await;
        let granted = actions.iter().position(|a| a == "consent.granted").unwrap();
        let installed = actions.iter().position(|a| a == "install").unwrap();
        assert!(granted < installed, "{actions:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_consent_migration_grants_preinstalled_plugins_once() {
        let f = fixture().await;
        write_plugin(&f.root.join(ID), &["tasks", "ytdlp"]);
        f.manager.load_all().await;

        let p = plugin(&f).await;
        assert_eq!(p["consentPending"], json!([]));
        assert_eq!(p["enabled"], true);
        let raw =
            f.db.get_config(&format!("plugin.{ID}.consent"))
                .await
                .unwrap()
                .expect("migrated consent");
        let record: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(record["source"], "migration");
        assert_eq!(record["permissions"], json!(["tasks", "ytdlp"]));
        assert!(
            audit_actions(&f)
                .await
                .contains(&"consent.migrated".to_owned())
        );

        // 迁移只发生一次：之后新增的插件不会被自动授权。
        let other = f.root.join("other@demo");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("manifest.json"),
            json!({"identity":"other@demo","name":"O","version":"1.0.0","permissions":["tasks"]})
                .to_string(),
        )
        .unwrap();
        f.manager.load_all().await;
        let list = call(&f, "daemon.plugin.list", json!({})).await.unwrap();
        let other = list
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["identity"] == "other@demo")
            .unwrap();
        assert_eq!(other["consentPending"], json!(["tasks"]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_audit_record_validates_and_clear_logs_itself() {
        let f = fixture().await;
        write_plugin(&f.root.join(ID), &[]);
        f.manager.load_all().await;

        for entries in [
            json!([{"identity": ID, "action": "fetch", "target": "", "outcome": "ok", "detail": ""}]),
            json!([{"identity": "ghost@x", "action": "desktop.load", "target": "", "outcome": "ok", "detail": ""}]),
            json!([{"identity": ID, "action": "desktop.load", "target": "", "outcome": "weird", "detail": ""}]),
        ] {
            let err = call(
                &f,
                "daemon.plugin.audit.record",
                json!({ "entries": entries }),
            )
            .await
            .unwrap_err();
            assert_eq!(
                err.data.as_ref().unwrap().code,
                ApplicationErrorCode::InvalidArgument
            );
        }
        let too_many: Vec<Value> = (0..101)
            .map(|_| json!({"identity": ID, "action": "desktop.call", "target": "", "outcome": "ok", "detail": ""}))
            .collect();
        assert!(
            call(
                &f,
                "daemon.plugin.audit.record",
                json!({ "entries": too_many })
            )
            .await
            .is_err()
        );

        call(
            &f,
            "daemon.plugin.audit.record",
            json!({"entries": [{"identity": ID, "action": "desktop.load", "target": "ui/a.js", "outcome": "ok", "detail": "fs:all"}]}),
        )
        .await
        .unwrap();
        let out = call(&f, "daemon.plugin.audit.list", json!({ "identity": ID }))
            .await
            .unwrap();
        let entry = &out["entries"][0];
        assert_eq!(entry["origin"], "desktop");
        assert_eq!(entry["action"], "desktop.load");
        assert_eq!(entry["target"], "ui/a.js");
        assert!(out.get("nextBeforeId").is_none());

        call(&f, "daemon.plugin.audit.clear", json!({ "identity": ID }))
            .await
            .unwrap();
        let out = call(&f, "daemon.plugin.audit.list", json!({ "identity": ID }))
            .await
            .unwrap();
        let actions: Vec<_> = out["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["action"].as_str().unwrap())
            .collect();
        assert_eq!(actions, ["audit.clear"]);

        call(&f, "daemon.plugin.audit.clear", json!({}))
            .await
            .unwrap();
        let out = call(&f, "daemon.plugin.audit.list", json!({}))
            .await
            .unwrap();
        assert_eq!(out["entries"][0]["identity"], "*");
        assert_eq!(out["entries"].as_array().unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plugin_audit_list_pages_with_before_id() {
        let f = fixture().await;
        write_plugin(&f.root.join(ID), &[]);
        f.manager.load_all().await;
        let entries: Vec<Value> = (0..5)
            .map(|i| json!({"identity": ID, "action": "desktop.call", "target": format!("m{i}"), "outcome": "ok", "detail": ""}))
            .collect();
        call(
            &f,
            "daemon.plugin.audit.record",
            json!({ "entries": entries }),
        )
        .await
        .unwrap();

        let first = call(&f, "daemon.plugin.audit.list", json!({ "limit": 2 }))
            .await
            .unwrap();
        assert_eq!(first["entries"].as_array().unwrap().len(), 2);
        let cursor = first["nextBeforeId"].as_i64().expect("more pages");
        let second = call(
            &f,
            "daemon.plugin.audit.list",
            json!({ "limit": 10, "beforeId": cursor }),
        )
        .await
        .unwrap();
        // 5 条上报 + 1 条迁移记录，首页取走 2 条。
        assert_eq!(second["entries"].as_array().unwrap().len(), 4);
        assert!(second.get("nextBeforeId").is_none());
    }
}
