//! 单线程 daemon actor：独占引擎、串行领域写入并驱动引擎事件循环。

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use base64::Engine as _;
#[cfg(feature = "plugins")]
use fluxdown_engine::download_manager::ResolvePreviewOutcome;
use fluxdown_engine::download_manager::{
    BT_DISABLED_MESSAGE, BatchItemOutcome, BoostError, CreateGroupSpec, CreateRejection,
    NewTaskSpec, OfflineRenewalOutcome, UNSUPPORTED_PROTOCOL_MESSAGE, rejects_unsupported_protocol,
};
use fluxdown_engine::file_exists::FileExistsBehavior;
use fluxdown_engine::model::RssSourceInfo;
use fluxdown_engine::rss::RssValidateOutcome;
use fluxdown_engine::{Engine, LoopOptions, StopReport};
use fluxdown_protocol::{
    ApplicationErrorCode, CreateTaskItem, CreateTaskOutcome, CreateTaskRequest, RpcErrorData,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::selection::DaemonSelection;

/// 生产命令队列容量。
pub const COMMAND_CAPACITY: usize = 64;

/// 最后一次领域活动后静默多久收缩数据库连接池内存（见 `Db::release_idle_memory`）。
const DB_MEMORY_TRIM_DELAY: Duration = Duration::from_secs(60);
const REDOWNLOAD_STOP_TIMEOUT: Duration = Duration::from_secs(10);

// Wait in the actor loop: the engine must release the old generation before
// the command can reread state or touch any files.
struct PendingRedownload {
    generation: u64,
    timer: tokio::task::AbortHandle,
    fallback: RestartFallback,
    ack: oneshot::Sender<Result<ActorResult, ActorError>>,
}

enum EngineEvent<T> {
    Wake(T),
    RedownloadTimeout(Result<(String, u64), tokio::task::JoinError>),
}

async fn next_engine_event<T>(
    next: impl Future<Output = T>,
    timers: &mut tokio::task::JoinSet<(String, u64)>,
) -> EngineEvent<T> {
    tokio::select! {
        // If both are ready, consume the worker completion before its timeout.
        biased;
        wake = next => EngineEvent::Wake(wake),
        Some(timer) = timers.join_next(), if !timers.is_empty() => EngineEvent::RedownloadTimeout(timer),
    }
}

/// 本机做种任务的登记选项（`daemon.task.seedLocal`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SeedLocalOptions {
    /// 任务级做种限制全部「不限制」。
    pub unlimited: bool,
    /// 以超级做种模式做种。
    pub super_seeding: bool,
    /// 首次挂载不做哈希校验（数据可信或种子刚由这份数据生成）。
    pub skip_check: bool,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod subscription_watch;
mod task_edit;

/// 新建一个任务的参数，各字段含义见 `DaemonCreateTaskParams`。
pub struct NewTask {
    pub request: CreateTaskRequest,
    pub torrent_file_bytes: Vec<u8>,
    pub hint_file_size: i64,
    pub hls_hint: bool,
    pub record_flv: bool,
    pub name_hint: String,
    pub name_is_hint: bool,
    pub browser_source: Option<fluxdown_protocol::daemon::BrowserSource>,
    pub unattended: bool,
    pub fresh_download: bool,
    pub category_route: Option<fluxdown_protocol::CategoryRouteDto>,
}

impl NewTask {
    /// 除请求与种子内容外没有其他线索的新建。
    pub fn new(request: CreateTaskRequest, torrent_file_bytes: Vec<u8>) -> Self {
        Self {
            request,
            torrent_file_bytes,
            hint_file_size: 0,
            hls_hint: false,
            record_flv: false,
            name_hint: String::new(),
            name_is_hint: false,
            browser_source: None,
            unattended: false,
            fresh_download: false,
            category_route: None,
        }
    }
}

/// 重新下载时不能原地重启（文件还在、BT 任务等）怎么办。
pub enum RestartFallback {
    /// 报错，原任务不动。
    Refuse,
    /// 删除原任务和文件，由调用方接着新建。旧客户端的两步流程：中途断线就丢了链接。
    DeleteOnly,
    /// 删除原任务和文件，随即按这份参数新建；参数不被接受时什么都不删。
    Replace(Box<NewTask>),
}

/// actor 领域操作。
pub enum ActorOperation {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    DropFolder(Box<crate::drop_folder::Command>),
    CreateTask(Box<NewTask>),
    BrowserDownloadStart {
        params: Box<fluxdown_protocol::DaemonBrowserDownloadStartParams>,
    },
    BrowserDownloadProgress {
        params: fluxdown_protocol::DaemonBrowserDownloadProgressParams,
    },
    BrowserDownloadComplete {
        params: fluxdown_protocol::DaemonBrowserDownloadCompleteParams,
    },
    BrowserDownloadFail {
        params: fluxdown_protocol::DaemonBrowserDownloadFailParams,
    },
    /// BT 任务实况（`daemon.task.btStatus`）：peer 与 tracker 状态。
    BtStatus {
        task_id: String,
    },
    /// BT 监听端口与端口映射实况（`daemon.bt.portStatus`）。
    BtPortStatus,
    /// 立即向 tracker 重新汇报（`daemon.task.reannounce`）。
    ReannounceTask {
        task_id: String,
    },
    /// BT 任务的文件表（`daemon.task.btFiles`）。
    BtTaskFiles {
        task_id: String,
    },
    /// 修改 BT 任务的文件优先级（`daemon.task.setFilePriorities`）：`(文件下标, 级别)`。
    SetTaskFilePriorities {
        task_id: String,
        priorities: Vec<(u32, u8)>,
    },
    /// 重命名 BT 任务里的一个文件（`daemon.task.renameBtFile`）。
    RenameBtFile {
        task_id: String,
        index: u32,
        path: String,
    },
    /// 强制重新校验未完成的 BT 任务（`daemon.task.recheck`）。
    RecheckTask {
        task_id: String,
    },
    /// 把任务数据移动到新的保存目录（`daemon.task.moveStorage`，搬移在 actor 之外）：
    /// BT 任务走 BT 会话搬移，其余协议走统一编辑的搬移。
    MoveTaskStorage {
        task_id: String,
        save_dir: String,
    },
    /// eD2K 任务实况（`daemon.task.ed2kStatus`）：源、服务器、Kad 节点与本机网络状态。
    Ed2kStatus {
        task_id: String,
    },
    /// BT 任务的分享材料（`daemon.task.torrentShare`）。
    TorrentShare {
        task_id: String,
        include_torrent: bool,
    },
    /// 本机做种（`daemon.task.seedLocal`）：`torrent_bytes` 已由服务层在 actor 之外生成 / 读取。
    SeedLocal {
        path: String,
        torrent_bytes: Vec<u8>,
        options: SeedLocalOptions,
    },
    /// 批量建任务（`daemon.task.createMany`）：保存目录与队列只解析一次，
    /// 整块一个事务落库，按 `batch_id` 幂等。
    CreateTasks {
        batch_id: String,
        /// 整块共享的选项（`url` / `fileName` / `checksum` 已由服务层校验为空）。
        common: Box<CreateTaskRequest>,
        items: Vec<CreateTaskItem>,
        /// 分类目录路由，对每一条生效，见 `DaemonCreateTasksParams::category_route`。
        category_route: Option<fluxdown_protocol::CategoryRouteDto>,
    },
    PauseTask {
        task_id: String,
    },
    ResumeTask {
        task_id: String,
    },
    SaveHtmlResponse {
        task_id: String,
    },
    RenameTask {
        task_id: String,
        file_name: String,
    },
    ChangeTaskUrl {
        task_id: String,
        url: String,
        audio_url: Option<String>,
    },
    RenewOfflineTask(Box<fluxdown_protocol::daemon::RenewOfflineTaskParams>),
    SetTaskSegments {
        task_id: String,
        segments: i32,
    },
    SetTaskProxy {
        task_id: String,
        proxy_url: String,
    },
    EditTask(Box<fluxdown_engine::task_edit::EditTask>),
    SetTaskPiecePicking {
        task_id: String,
        sequential: Option<bool>,
        first_last_pieces_first: Option<bool>,
    },
    /// `daemon.task.setBtLimits`：`None` = 该方向不变，`0` = 不限。
    SetTaskBtLimits {
        task_id: String,
        download_limit_bps: Option<i64>,
        upload_limit_bps: Option<i64>,
    },
    /// `daemon.task.setSuperSeeding`。
    SetTaskSuperSeeding {
        task_id: String,
        enabled: bool,
    },
    AddTaskWebSeed {
        task_id: String,
        url: String,
    },
    DeleteTask {
        task_id: String,
        delete_files: bool,
    },
    ClearTaskFile {
        task_id: String,
    },
    RestartMissingFile {
        task_id: String,
        fallback: RestartFallback,
    },
    PauseAll,
    ResumeAll,
    RescanFiles,
    PauseTasks {
        task_ids: Vec<String>,
    },
    ResumeTasks {
        task_ids: Vec<String>,
    },
    DeleteTasks {
        task_ids: Vec<String>,
        delete_files: bool,
    },
    CleanUnfinishedTasks {
        task_ids: Vec<String>,
    },
    SetTaskSeedLimits {
        task_id: String,
        ratio_limit_milli: i64,
        post_ratio_limit_milli: i64,
        seed_time_limit_minutes: i64,
        inactive_time_limit_minutes: i64,
        upload_limit_bps: i64,
    },
    /// 已完成 BT 任务的完整性校验（off-actor 哈希）。
    VerifyTask {
        task_id: String,
    },
    /// 已完成任务落盘文件的哈希（off-actor 读盘，actor 内写回）。
    HashTask {
        task_id: String,
        algorithm: fluxdown_engine::file_hash::HashAlgorithm,
        expected_hex: Option<String>,
    },
    CreateQueue {
        name: String,
        speed_limit_kbps: i64,
        upload_limit_kbps: i64,
        max_concurrent: i32,
        default_save_dir: String,
        default_segments: i32,
        default_user_agent: String,
    },
    UpdateQueue {
        queue_id: String,
        name: String,
        speed_limit_kbps: i64,
        upload_limit_kbps: i64,
        max_concurrent: i32,
        default_save_dir: String,
        default_segments: i32,
        default_user_agent: String,
    },
    DeleteQueue {
        queue_id: String,
    },
    StartQueue {
        queue_id: String,
    },
    StopQueue {
        queue_id: String,
    },
    SetQueueSchedule {
        queue_id: String,
        enabled: bool,
        start_time: String,
        stop_time: String,
        days: i32,
    },
    ReorderQueue {
        queue_id: String,
        task_ids: Vec<String>,
    },
    MoveToQueue {
        task_id: String,
        queue_id: String,
    },
    Boost {
        task_id: String,
    },
    TestProxy {
        proxy_type: String,
        host: String,
        port: String,
        username: String,
        password: String,
    },
    /// 按真实下载出口测量来源吞吐（准备在 actor 内、传输在 actor 外）。
    MeasureRoutes {
        request: fluxdown_engine::download_manager::net_probe::MeasureRequest,
    },
    PatchConfig {
        expected_revision: u64,
        values: BTreeMap<String, String>,
    },
    SetThrottleOverride {
        download_limit_bytes: Option<u64>,
        upload_limit_bytes: Option<u64>,
    },
    ClearConnPolicy,
    SiteAuthDelete {
        site: String,
    },
    SiteAuthSave {
        site: String,
        user: String,
        pass: String,
    },
    SiteAuthClear,
    CdnReportsPeek,
    CdnReportsAck {
        batch_id: String,
    },
    CdnConfigApply {
        values: BTreeMap<String, String>,
    },
    RefreshTrackerSubscription,
    RefreshEd2kServerSubscription,
    /// 刷新 Kad 节点（nodes.dat）订阅（`daemon.ed2k.nodesSubscription.refresh` 与启动时）。
    RefreshEd2kNodes,
    /// HighID / LowID 检测（`daemon.ed2k.idCheck`）。
    Ed2kIdCheck {
        params: fluxdown_protocol::Ed2kIdCheckParams,
    },
    /// Kad 引导（`daemon.ed2k.kadBootstrap`）。
    Ed2kKadBootstrap {
        params: fluxdown_protocol::Ed2kKadBootstrapParams,
    },
    MigrationLinkExport,
    MigrationLinkAck {
        revision: u64,
    },
    MigrationGatewayExport,
    MigrationGatewayAck {
        revision: u64,
    },
    CreateGroup {
        spec: Box<CreateGroupSpec>,
    },
    PauseGroup {
        group_id: String,
    },
    ResumeGroup {
        group_id: String,
    },
    DeleteGroup {
        group_id: String,
        delete_files: bool,
    },
    #[cfg(feature = "plugins")]
    ResolvePreview {
        url: String,
        cookies: String,
        referrer: String,
        user_agent: String,
        extra_headers: HashMap<String, String>,
    },
    #[cfg(feature = "plugins")]
    ResolveSource(fluxdown_engine::plugin::resolve_source::SourceResolveRequest),
    RssCreate {
        sync_only: bool,
        source: Box<RssSourceInfo>,
        synced_position: Option<i32>,
    },
    RssUpdate {
        sync_only: bool,
        source: Box<RssSourceInfo>,
        synced_position: Option<i32>,
    },
    RssReorder(Vec<String>),
    RssDisable(String),
    RssDelete {
        sync_only: bool,
        source_id: String,
    },
    RssRefresh {
        source_id: String,
    },
    RssItemAction {
        source_id: String,
        guids: Vec<String>,
        action: String,
    },
    /// 订阅列表：重读库（未读计数）并叠加内存运行态（上次检查时间等只在内存前进）。
    RssListSources,
    RssCategoryRoute(fluxdown_protocol::CategoryRouteDto),
    RssTransfer(serde_json::Value),
    RssValidate {
        discovery: fluxdown_engine::rss::Discovery,
        provider_id: String,
        provider_config: String,
        url: String,
        cookies: String,
        user_agent: String,
        proxy_url: String,
    },
    /// 剪贴板识别用的只读 HEAD 探测（off-actor）。
    LinkProbe {
        url: String,
    },
    /// 抓取 `.torrent` 链接的字节（off-actor），由服务层校验后再建 BT 任务。
    #[cfg(feature = "bt")]
    FetchTorrentUrl(fluxdown_engine::download_manager::TorrentUrlFetch),
    WebhookDeliveries,
    WebhookClear,
    WebhookSimulate,
    WebhookTest {
        endpoint_json: String,
    },
}

/// actor 操作结果。
pub enum ActorResult {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    DropFolder(crate::drop_folder::Reply),
    Unit,
    CleanedUnfinished(usize),
    RssDownloads(usize, Vec<oneshot::Receiver<usize>>),
    Created(String),
    ExistingTask(String),
    /// 清单建组：多条目为组，单条目为普通任务。
    GroupCreated(fluxdown_engine::download_manager::GroupCreation),
    /// 与 `CreateTasks` 的 `items` 逐条同序的结果。
    CreatedMany(Vec<CreateTaskOutcome>),
    Boolean(bool),
    Task(Box<fluxdown_protocol::TaskDto>),
    ProxyLatency(i64),
    Config(fluxdown_protocol::DaemonConfigSnapshot),
    ConnPolicy(fluxdown_protocol::ConnPolicySummaryDto),
    SiteAuth(Vec<fluxdown_protocol::SiteAuthEntryDto>),
    SiteAuthEntry(fluxdown_protocol::SiteAuthEntryDto),
    CdnLease(Option<fluxdown_protocol::CdnReportLeaseDto>),
    TrackerRefresh(fluxdown_protocol::TrackerSubRefreshResponse),
    Ed2kRefresh(fluxdown_protocol::Ed2kServerSubRefreshResponse),
    Ed2kNodesRefresh(fluxdown_protocol::Ed2kNodesSubRefreshResponse),
    Ed2kNetwork(Box<fluxdown_protocol::Ed2kNetworkDto>),
    Ed2kStatus(Box<fluxdown_protocol::Ed2kStatusDto>),
    Ed2kKadBootstrap(Box<fluxdown_protocol::Ed2kKadBootstrapDto>),
    LinkMigration(fluxdown_protocol::LinkMigrationExport),
    GatewayMigration(fluxdown_protocol::GatewayMigrationExport),
    #[cfg(feature = "plugins")]
    ResolvePreview(ResolvePreviewOutcome),
    #[cfg(feature = "plugins")]
    ResolveSource(fluxdown_engine::plugin::resolve_source::SourceResolveOutcome),
    RssValidation(Box<RssValidateOutcome>),
    LinkProbe(fluxdown_protocol::LinkProbeResult),
    #[cfg(feature = "bt")]
    TorrentBytes(Result<Vec<u8>, String>),
    NetMeasure(fluxdown_protocol::NetMeasureResultDto),
    RssSources(Vec<RssSourceInfo>),
    RssTransfer(serde_json::Value),
    WebhookDeliveries(Vec<fluxdown_engine::model::WebhookDelivery>),
    WebhookSimulation(usize),
    WebhookTest(Box<fluxdown_engine::model::WebhookDelivery>),
    TaskVerify(fluxdown_protocol::TaskVerifyResult),
    TaskHash(fluxdown_protocol::TaskHashResult),
    SeedLocal(fluxdown_protocol::SeedLocalResultDto),
    TorrentShare(Box<fluxdown_protocol::TorrentShareDto>),
    BtStatus(Box<fluxdown_protocol::BtStatusDto>),
    BtPortStatus(Box<fluxdown_protocol::BtPortStatusDto>),
    BtFiles(Box<fluxdown_protocol::BtFilesDto>),
}

/// actor 领域错误。
#[derive(Debug, thiserror::Error)]
pub enum ActorError {
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("operation failed: {0}")]
    Operation(String),
    #[error("config revision conflict; current revision is {current}")]
    RevisionConflict { current: u64 },
    #[error("resource not found")]
    NotFound,
    /// 资源正被另一操作占用（如同一任务的校验已在进行）。
    #[error("conflict: {0}")]
    Conflict(String),
    /// 任务当前状态不允许该操作（如对已完成 / 失败任务设优先下载）。
    #[error("task state conflict: {0}")]
    TaskStateConflict(String),
    #[error(
        "Restore the original save location and retry Delete File Only before editing the path"
    )]
    TaskFileClearPending,
    #[error(
        "{}",
        fluxdown_engine::download_manager::CHANGE_URL_CREDENTIAL_ORIGIN_ERROR
    )]
    ChangeUrlCredentialOrigin,
    #[error("{}", fluxdown_engine::download_manager::CHANGE_URL_CHECKPOINT_ERROR)]
    ChangeUrlCheckpoint,
    #[error("Offline delivery was not changed: file operations are busy")]
    OfflinePublicationBusy,
    #[error("Offline delivery was not changed: the previous task operation is still finishing")]
    OfflineTaskBusy,
    #[error(
        "Offline delivery was not changed: the retained video no longer matches the renewal target"
    )]
    OfflineTargetChanged,
    /// 删除被拒：任务文件删不掉，任务记录已保留（`in_use` = 文件正被其他程序占用）。
    #[error("{message}")]
    TaskFilesKept { in_use: bool, message: String },
    #[error("{}", fluxdown_engine::error::POST_ONLY_RESUME_MESSAGE)]
    BrowserRequestRequired,
    #[error("Could not restart the download: the previous download did not stop in time.")]
    TaskRestartTimeout,
}

/// daemon actor 命令。
pub enum DaemonCommand {
    Execute {
        operation: ActorOperation,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
    Shutdown {
        ack: oneshot::Sender<()>,
    },
}

/// off-actor 网络抓取回流，数据库提交只在 actor 内执行。
pub enum MaintenanceEvent {
    BrowserArchived {
        outcome: fluxdown_engine::download_manager::BrowserArchiveOutcome,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
    #[cfg(feature = "bt")]
    Tracker {
        outcome: fluxdown_engine::tracker_subscription::FetchOutcome,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
    #[cfg(feature = "ed2k")]
    Ed2k {
        outcome: fluxdown_engine::ed2k::server_subscription::ServerFetchOutcome,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
    #[cfg(feature = "ed2k")]
    Ed2kNodes {
        outcome: fluxdown_engine::ed2k::kad::NodesFetchOutcome,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
    #[cfg(feature = "ed2k")]
    Ed2kKadBootstrap {
        report: fluxdown_engine::ed2k::kad::BootstrapReport,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
    /// `daemon.task.hash` 的计算结果：写回与任务行发布在 actor 内。
    FileHash {
        outcome: fluxdown_engine::download_manager::FileHashOutcome,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
    /// `daemon.task.moveStorage` 在等下载循环退出：稍后再试一次。
    #[cfg(feature = "bt")]
    BtMoveRetry(BtMoveRequest),
    /// `daemon.task.moveStorage` 的搬移结果：落库与恢复任务状态在 actor 内。
    #[cfg(feature = "bt")]
    BtMoveDone {
        outcome: fluxdown_engine::download_manager::BtMoveOutcome,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
    TaskEditWait(Box<task_edit::PendingEdit>),
    TaskEditSettled {
        settled: Box<fluxdown_engine::download_manager::SettledTaskEdit>,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
    TaskEditDone {
        outcome: Box<fluxdown_engine::download_manager::TaskEditOutcome>,
        ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    },
}

/// 一次 `daemon.task.moveStorage` 请求（等待下载循环退出期间在 actor 与定时重试之间往返）。
#[cfg(feature = "bt")]
pub struct BtMoveRequest {
    task_id: String,
    save_dir: String,
    /// 等下载循环退出的截止时间。
    deadline: tokio::time::Instant,
    ack: oneshot::Sender<Result<ActorResult, ActorError>>,
}

/// `daemon.task.moveStorage` 等下载循环退出的上限：暂停后的收尾正常在一秒内结束。
#[cfg(feature = "bt")]
const BT_MOVE_STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// 等下载循环退出时两次检查的间隔。
#[cfg(feature = "bt")]
const BT_MOVE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(200);

/// daemon actor 命令入口。
#[derive(Clone)]
pub struct DaemonActorHandle {
    commands: mpsc::Sender<DaemonCommand>,
}

impl DaemonActorHandle {
    /// 执行领域操作；命令发送或回执丢失统一视为 unavailable。
    pub async fn execute(&self, operation: ActorOperation) -> Result<ActorResult, ActorCallError> {
        let (ack, response) = oneshot::channel();
        self.commands
            .send(DaemonCommand::Execute { operation, ack })
            .await
            .map_err(|_| ActorCallError::Unavailable)?;
        response
            .await
            .map_err(|_| ActorCallError::Unavailable)?
            .map_err(ActorCallError::Operation)
    }

    /// 请求 actor 完成关闭收尾。
    pub async fn shutdown(&self) -> Result<(), ActorCallError> {
        let (ack, response) = oneshot::channel();
        self.commands
            .send(DaemonCommand::Shutdown { ack })
            .await
            .map_err(|_| ActorCallError::Unavailable)?;
        response.await.map_err(|_| ActorCallError::Unavailable)
    }
}

#[cfg(test)]
impl DaemonActorHandle {
    pub(crate) fn disconnected() -> Self {
        let (commands, receiver) = mpsc::channel(1);
        drop(receiver);
        Self { commands }
    }

    pub(crate) fn test_channel() -> (Self, mpsc::Receiver<DaemonCommand>) {
        let (commands, receiver) = mpsc::channel(1);
        (Self { commands }, receiver)
    }
}

/// actor 调用失败。
#[derive(Debug, thiserror::Error)]
pub enum ActorCallError {
    #[error("daemon actor is unavailable")]
    Unavailable,
    #[error(transparent)]
    Operation(ActorError),
}

/// 停机前等浏览器下载归档的上限。
pub(crate) const ARCHIVE_STOP_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
/// 取消归档后等它放开发布锁的上限。
pub(crate) const ARCHIVE_ABANDON_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);

/// 启动独占引擎的 actor；任务返回引擎停机时没有完成的步骤。
pub fn spawn_actor(
    engine: Engine,
    selections: DaemonSelection,
    events: crate::event_hub::DaemonEventHub,
    cancel: CancellationToken,
) -> (DaemonActorHandle, tokio::task::JoinHandle<StopReport>) {
    let (commands, command_rx) = mpsc::channel(COMMAND_CAPACITY);
    let (maintenance_tx, maintenance_rx) = mpsc::unbounded_channel();
    let handle = DaemonActorHandle { commands };
    selections.spawn_task_watcher(cancel.clone());
    let task = tokio::spawn(run_actor(
        engine,
        command_rx,
        selections,
        events,
        maintenance_tx,
        maintenance_rx,
        cancel,
    ));
    (handle, task)
}

async fn run_actor(
    mut engine: Engine,
    mut commands: mpsc::Receiver<DaemonCommand>,
    selections: DaemonSelection,
    events: crate::event_hub::DaemonEventHub,
    maintenance_tx: mpsc::UnboundedSender<MaintenanceEvent>,
    mut maintenance_rx: mpsc::UnboundedReceiver<MaintenanceEvent>,
    cancel: CancellationToken,
) -> StopReport {
    // agent 会下发分类路由时，先不派发订阅，等首份路由到达。
    if std::env::var_os("FLUXDOWN_RSS_CATEGORY_BOOTSTRAP").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        engine.manager.rss_categories = None;
    }
    engine.start(LoopOptions::SERVICE).await;
    engine.manager.load_and_send_all_tasks().await;
    publish_webhook_history(&engine, &events);
    if let Ok(config) = engine.db.get_all_config().await {
        apply_log_limit(&config);
    }
    // 连接池空闲收缩：活动（命令 / 任务结束 / 维护提交等）后静默满 `DB_MEMORY_TRIM_DELAY`
    // 才执行一次，之后停表直到下一次活动——空闲期没有额外唤醒，也不读写磁盘。启动装载
    // 本身就是一次活动，所以初始即上弦。
    let db_memory_trim = tokio::time::sleep(DB_MEMORY_TRIM_DELAY);
    tokio::pin!(db_memory_trim);
    let mut db_memory_trim_armed = true;
    let mut redownloads = HashMap::<String, PendingRedownload>::new();
    let mut redownload_timers = tokio::task::JoinSet::new();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let mut folder_events = subscription_watch::start(engine.db.clone(), cancel.clone());
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let mut folder_events = mpsc::channel::<String>(1).1;

    loop {
        let rss_ready = engine.manager.rss_categories.is_some();
        tokio::select! {
            _ = cancel.cancelled() => break,
            Some(command) = commands.recv() => {
                arm_db_memory_trim(db_memory_trim.as_mut(), &mut db_memory_trim_armed);
                match command {
                    DaemonCommand::Execute { operation, ack } => {
                        let operation = match operation {
                            ActorOperation::RestartMissingFile { task_id, fallback } => {
                                if redownloads.contains_key(&task_id) {
                                    drop(ack.send(Err(ActorError::TaskStateConflict(
                                        "a redownload already waits for this task".into(),
                                    ))));
                                    continue;
                                }
                                if let Some(generation) = engine.manager.redownload_worker_generation(&task_id)
                                    && engine.db.load_task_by_id(&task_id).await.is_ok_and(|task| {
                                        task.is_some_and(|task| matches!(task.status, 3 | 4))
                                    })
                                {
                                    let deadline = tokio::time::Instant::now() + REDOWNLOAD_STOP_TIMEOUT;
                                    let timer_id = task_id.clone();
                                    let timer = redownload_timers.spawn(async move {
                                        tokio::time::sleep_until(deadline).await;
                                        (timer_id, generation)
                                    });
                                    redownloads.insert(task_id, PendingRedownload {
                                        generation, timer, fallback, ack,
                                    });
                                    continue;
                                }
                                ActorOperation::RestartMissingFile { task_id, fallback }
                            }
                            operation => operation,
                        };
                        dispatch_operation(
                            operation,
                            ack,
                            &mut engine,
                            &events,
                            &maintenance_tx,
                        )
                        .await;
                    }
                    DaemonCommand::Shutdown { ack } => {
                        selections.resolve_all_for_shutdown();
                        cancel.cancel();
                        if ack.send(()).is_err() {
                            tracing::debug!("daemon shutdown caller disconnected before acknowledgement");
                        }
                        break;
                    }
                }
            }
            event = next_engine_event(engine.next(), &mut redownload_timers) => match event {
                EngineEvent::Wake(wake) => {
                    let handled = engine.handle(wake).await;
                    if handled.active {
                        arm_db_memory_trim(db_memory_trim.as_mut(), &mut db_memory_trim_armed);
                    }
                    if let Some(run) = handled.finished
                        && redownloads.get(&run.task_id)
                            .is_some_and(|request| request.generation == run.generation)
                        && let Some(request) = redownloads.remove(&run.task_id)
                    {
                        request.timer.abort();
                        if !request.ack.is_closed() {
                            dispatch_operation(
                                ActorOperation::RestartMissingFile {
                                    task_id: run.task_id,
                                    fallback: request.fallback,
                                },
                                request.ack, &mut engine, &events, &maintenance_tx,
                            ).await;
                        }
                    }
                }
                EngineEvent::RedownloadTimeout(Ok((task_id, generation))) => {
                    if redownloads.get(&task_id).is_some_and(|request| request.generation == generation)
                        && let Some(request) = redownloads.remove(&task_id)
                    {
                        drop(request.ack.send(Err(ActorError::TaskRestartTimeout)));
                    }
                }
                EngineEvent::RedownloadTimeout(Err(_)) => {}
            },
            Some(id) = folder_events.recv(), if rss_ready => {
                if engine.manager.rss.source(&id).is_some_and(|source| {
                    source.enabled
                        && source.provider_id == fluxdown_engine::subscription_local::FOLDER
                }) {
                    engine.manager.schedule_rss_refresh(&id);
                }
            }
            Some(event) = maintenance_rx.recv() => {
                arm_db_memory_trim(db_memory_trim.as_mut(), &mut db_memory_trim_armed);
                commit_maintenance(event, &mut engine, &events, &maintenance_tx).await;
            }
            () = &mut db_memory_trim, if db_memory_trim_armed => {
                db_memory_trim_armed = false;
                // 下载 / 排队期间连接一直在用，收缩只会来回重建；最后一个任务结束会重新上弦。
                if !engine.manager.has_pending_downloads() {
                    release_idle_db_memory(&engine.db).await;
                }
            }
        }
    }

    drop(redownloads);
    drop(redownload_timers);
    finish_browser_archives(&mut engine, &events, &maintenance_tx, &mut maintenance_rx).await;
    let report = engine.stop().await;
    selections.resolve_all_for_shutdown();
    commands.close();
    while let Some(command) = commands.recv().await {
        match command {
            DaemonCommand::Execute { ack, .. } => {
                if ack
                    .send(Err(ActorError::Operation(
                        "daemon is shutting down".to_owned(),
                    )))
                    .is_err()
                {
                    tracing::debug!("daemon caller disconnected during shutdown");
                }
            }
            DaemonCommand::Shutdown { ack } => {
                if ack.send(()).is_err() {
                    tracing::debug!("daemon shutdown caller disconnected before acknowledgement");
                }
            }
        }
    }
    report
}

/// 领域活动后把连接池空闲收缩推迟到 `DB_MEMORY_TRIM_DELAY` 之后。
fn arm_db_memory_trim(timer: std::pin::Pin<&mut tokio::time::Sleep>, armed: &mut bool) {
    timer.reset(tokio::time::Instant::now() + DB_MEMORY_TRIM_DELAY);
    *armed = true;
}

async fn release_idle_db_memory(db: &fluxdown_engine::db::Db) {
    match db.release_idle_memory().await {
        Ok(0) => {}
        Ok(closed) => tracing::debug!(closed, "released idle database connections"),
        Err(error) => tracing::warn!(%error, "releasing idle database memory failed"),
    }
}

/// 本构建没有对应协议后端（`bt` / `ed2k` feature 关闭）：明确拒绝 tracker / eD2K
/// 订阅这类只对该协议有意义的维护操作，而不是静默成功。
#[cfg(not(all(feature = "bt", feature = "ed2k")))]
fn reject_unsupported_maintenance(ack: oneshot::Sender<Result<ActorResult, ActorError>>) {
    if ack
        .send(Err(ActorError::InvalidArgument(
            UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
        )))
        .is_err()
    {
        tracing::debug!("maintenance caller disconnected before unsupported-protocol rejection");
    }
}

async fn dispatch_operation(
    operation: ActorOperation,
    ack: oneshot::Sender<Result<ActorResult, ActorError>>,
    engine: &mut Engine,
    events: &crate::event_hub::DaemonEventHub,
    maintenance_tx: &mpsc::UnboundedSender<MaintenanceEvent>,
) {
    match operation {
        ActorOperation::TorrentShare {
            task_id,
            include_torrent,
        } => {
            #[cfg(feature = "bt")]
            {
                let work = engine.manager.torrent_share(&task_id, include_torrent);
                tokio::spawn(async move {
                    let result = async {
                        use fluxdown_engine::bt_local_seed::LocalSeedError;
                        let (share, torrent) = work.await.map_err(|error| match error {
                            LocalSeedError::InvalidArgument(message) => {
                                ActorError::InvalidArgument(message)
                            }
                            error @ LocalSeedError::Duplicate { .. } => {
                                ActorError::Operation(error.to_string())
                            }
                            LocalSeedError::Operation(message) => ActorError::Operation(message),
                        })?;
                        let torrent_b64 = match torrent {
                            Some(bytes) => Some(
                                tokio::task::spawn_blocking(move || {
                                    base64::engine::general_purpose::STANDARD.encode(bytes)
                                })
                                .await
                                .map_err(|error| {
                                    ActorError::Operation(format!("torrent encoding: {error}"))
                                })?,
                            ),
                            None => None,
                        };
                        Ok(ActorResult::TorrentShare(Box::new(
                            fluxdown_protocol::TorrentShareDto {
                                info_hash: share.info_hash,
                                info_hash_v2: share.info_hash_v2,
                                name: share.name,
                                magnet: share.magnet,
                                torrent_b64,
                            },
                        )))
                    }
                    .await;
                    if ack.send(result).is_err() {
                        tracing::debug!("torrent share caller disconnected before result");
                    }
                });
            }
            #[cfg(not(feature = "bt"))]
            {
                let _ = (task_id, include_torrent);
                if ack
                    .send(Err(ActorError::InvalidArgument(
                        UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                    )))
                    .is_err()
                {
                    tracing::debug!("torrent share caller disconnected before rejection");
                }
            }
        }
        ActorOperation::BrowserDownloadComplete { params } => {
            let job = engine
                .manager
                .begin_browser_archive(
                    &params.task_id,
                    std::path::Path::new(&params.source_path),
                    params.file_name.as_deref(),
                )
                .await;
            match job {
                Ok(job) => {
                    let tx = maintenance_tx.clone();
                    tokio::spawn(async move {
                        let outcome = job.run().await;
                        if tx
                            .send(MaintenanceEvent::BrowserArchived { outcome, ack })
                            .is_err()
                        {
                            tracing::debug!(
                                "daemon actor closed before a browser download was archived"
                            );
                        }
                    });
                }
                Err(error) => task_edit::reply(ack, Err(ActorError::Operation(error))),
            }
        }
        ActorOperation::EditTask(params) => {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
            let result = engine.manager.begin_task_edit(*params).await;
            task_edit::step(result, ack, deadline, engine, maintenance_tx).await;
        }
        #[cfg(feature = "plugins")]
        ActorOperation::ResolvePreview {
            url,
            cookies,
            referrer,
            user_agent,
            extra_headers,
        } => {
            let receiver = engine.manager.spawn_resolve_preview(
                url,
                cookies,
                referrer,
                user_agent,
                extra_headers,
            );
            tokio::spawn(async move {
                let result = receiver
                    .await
                    .map(ActorResult::ResolvePreview)
                    .map_err(|_| {
                        ActorError::Operation("resolve preview worker dropped".to_owned())
                    });
                if let Err(result) = ack.send(result) {
                    match result {
                        Err(ActorError::Operation(error)) => {
                            tracing::warn!(%error, "resolve preview failed after caller disconnected");
                        }
                        _ => tracing::debug!("resolve preview caller disconnected before result"),
                    }
                }
            });
        }
        #[cfg(feature = "plugins")]
        ActorOperation::ResolveSource(request) => {
            let receiver = engine.manager.spawn_resolve_source(request);
            tokio::spawn(async move {
                let result = receiver
                    .await
                    .map(ActorResult::ResolveSource)
                    .map_err(|_| ActorError::Operation("resolve source worker dropped".to_owned()));
                if ack.send(result).is_err() {
                    tracing::debug!("resolve source caller disconnected before result");
                }
            });
        }
        ActorOperation::RefreshTrackerSubscription => {
            #[cfg(feature = "bt")]
            {
                let config = match engine.db.get_all_config().await {
                    Ok(config) => config,
                    Err(error) => {
                        if ack
                            .send(Err(ActorError::Operation(format!("{error:#}"))))
                            .is_err()
                        {
                            tracing::warn!(%error, "tracker refresh config read failed after caller disconnected");
                        }
                        return;
                    }
                };
                let urls = config
                    .get("bt_tracker_sub_urls")
                    .cloned()
                    .unwrap_or_else(fluxdown_engine::config_defaults::default_subscription_urls);
                let proxy = engine.manager.proxy_config().clone();
                let maintenance_tx = maintenance_tx.clone();
                tokio::spawn(async move {
                    let outcome =
                        fluxdown_engine::tracker_subscription::fetch_subscriptions(&urls, &proxy)
                            .await;
                    if maintenance_tx
                        .send(MaintenanceEvent::Tracker { outcome, ack })
                        .is_err()
                    {
                        // Actor 已关闭，未提交的结果丢弃并关闭回执，等待者收到 Unavailable。
                        tracing::debug!("daemon actor closed before tracker refresh commit");
                    }
                });
            }
            #[cfg(not(feature = "bt"))]
            reject_unsupported_maintenance(ack);
        }
        ActorOperation::RefreshEd2kServerSubscription => {
            #[cfg(feature = "ed2k")]
            {
                let config = match engine.db.get_all_config().await {
                    Ok(config) => config,
                    Err(error) => {
                        if ack
                            .send(Err(ActorError::Operation(format!("{error:#}"))))
                            .is_err()
                        {
                            tracing::warn!(%error, "ED2K refresh config read failed after caller disconnected");
                        }
                        return;
                    }
                };
                let urls = config
                    .get("ed2k_server_sub_urls")
                    .cloned()
                    .unwrap_or_else(fluxdown_engine::config_defaults::default_server_met_urls);
                let proxy = engine.manager.proxy_config().clone();
                let maintenance_tx = maintenance_tx.clone();
                tokio::spawn(async move {
                    let outcome =
                        fluxdown_engine::ed2k::server_subscription::fetch_server_subscriptions(
                            &urls, &proxy,
                        )
                        .await;
                    if maintenance_tx
                        .send(MaintenanceEvent::Ed2k { outcome, ack })
                        .is_err()
                    {
                        // Actor 已关闭，未提交的结果丢弃并关闭回执，等待者收到 Unavailable。
                        tracing::debug!("daemon actor closed before ED2K refresh commit");
                    }
                });
            }
            #[cfg(not(feature = "ed2k"))]
            reject_unsupported_maintenance(ack);
        }
        ActorOperation::RefreshEd2kNodes => {
            #[cfg(feature = "ed2k")]
            {
                let urls = match engine.db.get_config("ed2k_nodes_dat_url").await {
                    Ok(urls) => urls.unwrap_or_default(),
                    Err(error) => {
                        if ack
                            .send(Err(ActorError::Operation(format!("{error:#}"))))
                            .is_err()
                        {
                            tracing::warn!(%error, "ED2K nodes config read failed after caller disconnected");
                        }
                        return;
                    }
                };
                let proxy = engine.manager.proxy_config().clone();
                let maintenance_tx = maintenance_tx.clone();
                tokio::spawn(async move {
                    let outcome =
                        fluxdown_engine::ed2k::kad::fetch_nodes_subscriptions(&urls, &proxy).await;
                    if maintenance_tx
                        .send(MaintenanceEvent::Ed2kNodes { outcome, ack })
                        .is_err()
                    {
                        // Actor 已关闭，未提交的结果丢弃并关闭回执，等待者收到 Unavailable。
                        tracing::debug!("daemon actor closed before ED2K nodes commit");
                    }
                });
            }
            #[cfg(not(feature = "ed2k"))]
            reject_unsupported_maintenance(ack);
        }
        ActorOperation::Ed2kIdCheck { params } => {
            #[cfg(feature = "ed2k")]
            {
                use fluxdown_engine::ed2k::client::IdCheckTarget;
                use fluxdown_protocol::Ed2kIdCheckTarget;
                let target = match params.target {
                    Ed2kIdCheckTarget::Auto => IdCheckTarget::Auto,
                    Ed2kIdCheckTarget::Session => IdCheckTarget::Session,
                    Ed2kIdCheckTarget::List => IdCheckTarget::List,
                    Ed2kIdCheckTarget::Server => IdCheckTarget::Server(params.server),
                };
                // 检测要等 UPnP 映射与服务器登录，可达数十秒：只在 actor 内取一份库句柄。
                let db = engine.db.clone();
                tokio::spawn(async move {
                    let result = fluxdown_engine::ed2k::check_id(db, target)
                        .await
                        .map(|view| ActorResult::Ed2kNetwork(Box::new(ed2k_network_to_dto(view))))
                        .map_err(|error| ActorError::Operation(format!("{error:#}")));
                    if let Err(result) = ack.send(result) {
                        match result {
                            Err(ActorError::Operation(error)) => {
                                tracing::warn!(%error, "ED2K id check failed after caller disconnected");
                            }
                            _ => tracing::debug!("ED2K id check caller disconnected before result"),
                        }
                    }
                });
            }
            #[cfg(not(feature = "ed2k"))]
            {
                let _ = params;
                reject_unsupported_maintenance(ack);
            }
        }
        ActorOperation::Ed2kKadBootstrap { params } => {
            #[cfg(feature = "ed2k")]
            {
                use fluxdown_engine::ed2k::kad::BootstrapSource;
                use fluxdown_protocol::Ed2kKadBootstrapSource;
                let source = match params.source {
                    Ed2kKadBootstrapSource::Known => BootstrapSource::Known,
                    Ed2kKadBootstrapSource::Url => BootstrapSource::Url(params.url),
                    Ed2kKadBootstrapSource::Node => BootstrapSource::Node {
                        host: params.host,
                        port: params.port,
                    },
                };
                // actor 内只读配置；取 nodes.dat、解析域名与 UDP 握手都在 actor 之外。
                let inputs = async {
                    let cached = fluxdown_engine::ed2k::load_nodes_dat(&engine.db).await?;
                    let urls = engine
                        .db
                        .get_config("ed2k_nodes_dat_url")
                        .await?
                        .unwrap_or_default();
                    let listen_port = engine
                        .db
                        .get_config("ed2k_listen_port")
                        .await?
                        .and_then(|value| value.parse::<u16>().ok())
                        .unwrap_or(0);
                    let proxy_url = engine
                        .db
                        .get_config(fluxdown_engine::protocol_proxy::ED2K_KEY)
                        .await?
                        .unwrap_or_default();
                    Ok::<_, fluxdown_engine::error::DbError>((cached, urls, listen_port, proxy_url))
                }
                .await;
                let (cached, urls, listen_port, proxy_url) = match inputs {
                    Ok(inputs) => inputs,
                    Err(error) => {
                        if ack
                            .send(Err(ActorError::Operation(format!("{error:#}"))))
                            .is_err()
                        {
                            tracing::warn!(%error, "Kad bootstrap config read failed after caller disconnected");
                        }
                        return;
                    }
                };
                let proxy = engine.manager.proxy_config().clone();
                let maintenance_tx = maintenance_tx.clone();
                tokio::spawn(async move {
                    let report = fluxdown_engine::ed2k::kad::bootstrap(
                        source,
                        &cached,
                        &urls,
                        listen_port,
                        &proxy,
                        &proxy_url,
                    )
                    .await;
                    if maintenance_tx
                        .send(MaintenanceEvent::Ed2kKadBootstrap { report, ack })
                        .is_err()
                    {
                        // Actor 已关闭，未提交的结果丢弃并关闭回执，等待者收到 Unavailable。
                        tracing::debug!("daemon actor closed before Kad bootstrap commit");
                    }
                });
            }
            #[cfg(not(feature = "ed2k"))]
            {
                let _ = params;
                reject_unsupported_maintenance(ack);
            }
        }
        ActorOperation::RssValidate {
            discovery,
            provider_id,
            provider_config,
            url,
            cookies,
            user_agent,
            proxy_url,
        } => {
            let future = engine.manager.rss_validate_future(
                discovery,
                provider_id,
                provider_config,
                url,
                cookies,
                user_agent,
                proxy_url,
            );
            tokio::spawn(async move {
                if ack
                    .send(Ok(ActorResult::RssValidation(Box::new(future.await))))
                    .is_err()
                {
                    tracing::debug!("RSS validation caller disconnected before result");
                }
            });
        }
        ActorOperation::LinkProbe { url } => {
            let future = engine.manager.link_probe_future(url).await;
            tokio::spawn(async move {
                let result = link_probe_to_dto(future.await);
                if ack.send(Ok(ActorResult::LinkProbe(result))).is_err() {
                    tracing::debug!("link probe caller disconnected before result");
                }
            });
        }
        #[cfg(feature = "bt")]
        ActorOperation::FetchTorrentUrl(mut request) => {
            // 与随后的建任务同一套代理校验与默认队列解析，队列级 User-Agent 才对得上。
            let resolved = async {
                let proxy_url = checked_proxy_url(&request.proxy_url)?;
                let queue_id = resolve_queue_id(&engine.db, request.queue_id).await?;
                Ok((proxy_url, queue_id))
            };
            (request.proxy_url, request.queue_id) = match resolved.await {
                Ok(resolved) => resolved,
                Err(error) => {
                    if ack.send(Err(error)).is_err() {
                        tracing::debug!("torrent fetch caller disconnected before result");
                    }
                    return;
                }
            };
            let future = engine.manager.torrent_url_fetch_future(request).await;
            tokio::spawn(async move {
                let result = ActorResult::TorrentBytes(future.await);
                if ack.send(Ok(result)).is_err() {
                    tracing::debug!("torrent fetch caller disconnected before result");
                }
            });
        }
        ActorOperation::MeasureRoutes { request } => {
            match engine.manager.measure_routes_future(request).await {
                Ok(future) => {
                    // 测量最长数分钟且不再读写引擎状态，不能占用 actor 循环；调用方断开
                    // （RPC 取消、AI 执行被取消）即停止，不再继续消耗流量。
                    let mut ack = ack;
                    tokio::spawn(async move {
                        let report = tokio::select! {
                            report = future => report,
                            () = ack.closed() => {
                                tracing::debug!("route measurement caller disconnected; measurement stopped");
                                return;
                            }
                        };
                        let result = fluxdown_engine_protocol::net_measure_to_dto(report);
                        if ack.send(Ok(ActorResult::NetMeasure(result))).is_err() {
                            tracing::debug!("route measurement caller disconnected before result");
                        }
                    });
                }
                Err(error) => {
                    if ack.send(Err(measure_error(error))).is_err() {
                        tracing::debug!("route measurement caller disconnected before rejection");
                    }
                }
            }
        }
        #[cfg_attr(not(feature = "bt"), allow(unused_variables))]
        ActorOperation::VerifyTask { task_id } => {
            #[cfg(feature = "bt")]
            {
                let result = match engine.manager.bt_integrity_check_future(&task_id).await {
                    Ok(future) => {
                        tokio::spawn(async move {
                            let result = future
                                .await
                                .map(|report| ActorResult::TaskVerify(task_verify_to_dto(report)))
                                .map_err(integrity_error);
                            if ack.send(result).is_err() {
                                tracing::debug!(
                                    "integrity check caller disconnected before result"
                                );
                            }
                        });
                        return;
                    }
                    Err(error) => Err(integrity_error(error)),
                };
                if ack.send(result).is_err() {
                    tracing::debug!("integrity check caller disconnected before rejection");
                }
            }
            #[cfg(not(feature = "bt"))]
            {
                if ack
                    .send(Err(ActorError::InvalidArgument(
                        UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                    )))
                    .is_err()
                {
                    tracing::debug!("integrity check caller disconnected before rejection");
                }
            }
        }
        ActorOperation::HashTask {
            task_id,
            algorithm,
            expected_hex,
        } => {
            match engine
                .manager
                .file_hash_future(&task_id, algorithm, expected_hex.as_deref())
                .await
            {
                Ok(future) => {
                    let maintenance_tx = maintenance_tx.clone();
                    tokio::spawn(async move {
                        let outcome = future.await;
                        if maintenance_tx
                            .send(MaintenanceEvent::FileHash { outcome, ack })
                            .is_err()
                        {
                            // Actor 已关闭，结果不写回；回执随事件丢弃，等待者收到 Unavailable。
                            tracing::debug!("daemon actor closed before file hash commit");
                        }
                    });
                }
                Err(error) => {
                    if ack.send(Err(file_hash_error(error))).is_err() {
                        tracing::debug!("file hash caller disconnected before rejection");
                    }
                }
            }
        }
        ActorOperation::TestProxy {
            proxy_type,
            host,
            port,
            username,
            password,
        } => {
            // 连通性测试最长数十秒且不依赖引擎状态，不能占用 actor 循环。
            tokio::spawn(async move {
                let result = fluxdown_engine::http_client::test_proxy_connection(
                    &proxy_type,
                    &host,
                    &port,
                    &username,
                    &password,
                )
                .await
                .map(ActorResult::ProxyLatency)
                .map_err(|error| ActorError::Operation(format!("{error:#}")));
                if let Err(result) = ack.send(result) {
                    match result {
                        Err(ActorError::Operation(error)) => {
                            tracing::warn!(%error, "proxy test failed after caller disconnected");
                        }
                        _ => tracing::debug!("proxy test caller disconnected before result"),
                    }
                }
            });
        }
        ActorOperation::MoveTaskStorage { task_id, save_dir } => {
            // 非 BT 任务（HTTP / FTP / eD2K / HLS…）走统一编辑的搬移：同一套
            // 「停写入 → 复制发布 → 落库 → 删源」与中断恢复日志。
            match fluxdown_engine::task_edit::storage_move(&engine.db, &task_id, &save_dir).await {
                Ok(Some(patch)) => {
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
                    let result = engine.manager.begin_task_edit(patch).await;
                    task_edit::step(result, ack, deadline, engine, maintenance_tx).await;
                }
                Ok(None) => {
                    #[cfg(feature = "bt")]
                    start_bt_move(
                        engine,
                        maintenance_tx,
                        BtMoveRequest {
                            task_id,
                            save_dir,
                            deadline: tokio::time::Instant::now() + BT_MOVE_STOP_TIMEOUT,
                            ack,
                        },
                    )
                    .await;
                    #[cfg(not(feature = "bt"))]
                    task_edit::reply(
                        ack,
                        Err(ActorError::InvalidArgument(
                            UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                        )),
                    );
                }
                Err(error) => task_edit::reply(ack, Err(task_edit::edit_error(error))),
            }
        }
        ActorOperation::WebhookTest { endpoint_json } => {
            let dispatcher = engine.manager.webhook();
            tokio::spawn(async move {
                let result =
                    serde_json::from_str::<fluxdown_engine::webhook::EndpointSpec>(&endpoint_json)
                        .map_err(|error| ActorError::InvalidArgument(error.to_string()));
                let result = match result {
                    Ok(spec) => Ok(ActorResult::WebhookTest(Box::new(
                        dispatcher.test_endpoint(spec).await,
                    ))),
                    Err(error) => Err(error),
                };
                if let Err(result) = ack.send(result) {
                    match result {
                        Err(ActorError::Operation(error)) => {
                            tracing::warn!(%error, "webhook test failed after caller disconnected");
                        }
                        _ => tracing::debug!("webhook test caller disconnected before result"),
                    }
                }
            });
        }
        operation => {
            // Poll the import pipeline beside, not inside, the large general RPC future.
            // Otherwise even a consent read adds its frame to the entire creation stack.
            let result = match operation {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                ActorOperation::DropFolder(command) => {
                    let job: std::pin::Pin<Box<dyn Future<Output = _> + Send + '_>> =
                        Box::pin(execute_drop_folder(*command, engine));
                    job.await
                }
                other => execute_operation(other, engine, events).await,
            };
            if let Err(result) = ack.send(result) {
                match result {
                    Err(ActorError::Operation(error)) => {
                        tracing::warn!(%error, "daemon operation failed after caller disconnected");
                    }
                    _ => tracing::debug!("daemon operation caller disconnected before result"),
                }
            }
        }
    }
}

/// BT 被禁用或协议不支持：在落库前回报明确原因，而不是让 create_task 的无原因 `None`
/// 变成误导性的「failed to persist task」。
fn check_new_task_url(
    engine: &Engine,
    url: &str,
    torrent_file_bytes: &[u8],
) -> Result<(), ActorError> {
    if engine.manager.rejects_new_bt_task(url, torrent_file_bytes) {
        return Err(ActorError::InvalidArgument(BT_DISABLED_MESSAGE.to_owned()));
    }
    if rejects_unsupported_protocol(url) {
        return Err(ActorError::InvalidArgument(
            UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
        ));
    }
    Ok(())
}

/// 单次代理与修改任务代理同一套校验：写错的地址在建任务时就报错。
fn checked_proxy_url(proxy_url: &str) -> Result<String, ActorError> {
    fluxdown_engine::proxy_config::ProxyConfig::normalize_task_url(proxy_url)
        .map_err(ActorError::InvalidArgument)
}

/// 新建前的全部检查，不产生任何改动；通过之后只剩写库会失败。
async fn accept_new_task(engine: &mut Engine, task: NewTask) -> Result<NewTaskSpec, ActorError> {
    let NewTask {
        request,
        mut torrent_file_bytes,
        hint_file_size,
        hls_hint,
        record_flv,
        name_hint,
        name_is_hint,
        browser_source,
        unattended,
        fresh_download,
        category_route,
    } = task;
    if torrent_file_bytes.is_empty() {
        torrent_file_bytes = decode_torrent_b64(request.torrent_b64.as_deref())?;
    }
    check_new_task_url(engine, &request.url, &torrent_file_bytes)?;
    let proxy_url = checked_proxy_url(&request.proxy_url)?;
    let save_dir = resolve_save_dir(&engine.db, request.save_dir).await?;
    let queue_id = resolve_queue_id(&engine.db, request.queue_id).await?;
    Ok(NewTaskSpec {
        url: request.url,
        save_dir,
        file_name: request.file_name,
        segments: request.segments,
        cookies: request.cookies,
        referrer: request.referrer,
        hint_file_size,
        hls_hint,
        record_flv,
        name_hint,
        name_is_hint,
        browser_source: browser_source.and_then(|source| {
            fluxdown_engine::model::BrowserSource::from_urls(
                source.page_url.as_deref(),
                source.first_url.as_deref(),
            )
        }),
        torrent_file_bytes,
        proxy_url,
        user_agent: request.user_agent,
        queue_id,
        checksum: request.checksum,
        ignore_tls_errors: request.ignore_tls_errors,
        extra_headers: request.headers.unwrap_or_default(),
        method: request.method,
        body: request
            .body
            .map(fluxdown_engine_protocol::request_body_to_engine),
        audio_url: request.audio_url,
        start_paused: request.start_paused,
        http_user: request.http_user,
        http_password: request.http_password,
        save_site_auth: request.save_site_auth,
        unattended_selection: unattended,
        fresh_download,
        category_route: category_route.map(fluxdown_engine_protocol::category_route_to_engine),
        ..Default::default()
    })
}

async fn insert_new_task(
    engine: &mut Engine,
    spec: NewTaskSpec,
) -> Result<ActorResult, ActorError> {
    let (task_id, inserted) = engine
        .manager
        .create_task_with_receipt(spec)
        .await
        .ok_or_else(|| ActorError::Operation("failed to persist task".to_owned()))?;
    Ok(if inserted {
        ActorResult::Created(task_id)
    } else {
        ActorResult::ExistingTask(task_id)
    })
}

/// 重新下载：能原地重启就重启（`Boolean(false)`），否则按 `fallback` 处理。会被拒绝的新建
/// 在删除之前就报错，原任务、文件和链接都还在。
async fn restart_task_file(
    engine: &mut Engine,
    task_id: &str,
    fallback: RestartFallback,
) -> Result<ActorResult, ActorError> {
    let replacement = match fallback {
        RestartFallback::Refuse => {
            engine
                .manager
                .restart_missing_task_file(task_id)
                .await
                .map_err(restart_file_error)?;
            return Ok(ActorResult::Unit);
        }
        RestartFallback::DeleteOnly => None,
        RestartFallback::Replace(task) => Some(*task),
    };
    // 删旧重建须由 actor 在核对库里的状态后授权。
    if engine
        .manager
        .try_restart_missing_task_file(task_id)
        .await
        .map_err(restart_file_error)?
    {
        return Ok(ActorResult::Boolean(false));
    }
    let replacement = match replacement {
        Some(task) => Some(accept_new_task(engine, task).await?),
        None => {
            // 调用方会用其中一个地址新建。
            if let Some(task) = engine
                .db
                .load_task_by_id(task_id)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?
            {
                for url in [&task.url, &task.origin_url] {
                    check_new_task_url(engine, url, &[])?;
                }
            }
            None
        }
    };
    let result = engine.manager.delete_task(task_id, true).await;
    engine.manager.send_tasks_snapshot().await;
    result.map_err(delete_task_error)?;
    match replacement {
        Some(spec) => insert_new_task(engine, spec).await,
        None => Ok(ActorResult::Boolean(true)),
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn execute_drop_folder(
    command: crate::drop_folder::Command,
    engine: &mut Engine,
) -> Result<ActorResult, ActorError> {
    let queue = if matches!(command, crate::drop_folder::Command::Page { .. }) {
        resolve_queue_id(&engine.db, String::new()).await?
    } else {
        String::new()
    };
    command
        .run(engine, &queue)
        .await
        .map(ActorResult::DropFolder)
}

async fn refresh_task_settings(
    db: &fluxdown_engine::db::Db,
    events: &crate::event_hub::DaemonEventHub,
    task_id: &str,
) {
    let _order = db.lock_event_order().await;
    match db.load_task_by_id(task_id).await {
        Ok(Some(task)) => events.publish_task_settings(task),
        Ok(None) => tracing::debug!("task removed before settings refresh"),
        Err(error) => tracing::warn!(%error, "cannot refresh saved task settings"),
    }
}

async fn execute_operation(
    operation: ActorOperation,
    engine: &mut Engine,
    events: &crate::event_hub::DaemonEventHub,
) -> Result<ActorResult, ActorError> {
    match operation {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        ActorOperation::DropFolder(_) => unreachable!("handled by dispatch_operation"),
        ActorOperation::CreateTask(task) => {
            let spec = accept_new_task(engine, *task).await?;
            return insert_new_task(engine, spec).await;
        }
        ActorOperation::BrowserDownloadStart { params } => {
            let params = *params;
            let save_dir = resolve_save_dir(&engine.db, params.save_dir).await?;
            let queue_id = resolve_queue_id(&engine.db, params.queue_id).await?;
            let task_id = engine
                .manager
                .start_browser_download(
                    fluxdown_engine::download_manager::BrowserDownloadStartSpec {
                        url: params.url,
                        file_name: params.file_name,
                        save_dir,
                        queue_id,
                        referrer: params.referrer,
                        total_bytes: params.total_bytes,
                        request_method: params.request_method,
                        category_route: params
                            .category_route
                            .map(fluxdown_engine_protocol::category_route_to_engine),
                    },
                )
                .await
                .map_err(ActorError::Operation)?;
            return Ok(ActorResult::Created(task_id));
        }
        ActorOperation::BrowserDownloadProgress { params } => {
            let active = engine
                .manager
                .report_browser_download_progress(
                    &params.task_id,
                    params.downloaded_bytes,
                    params.total_bytes,
                    params.speed,
                )
                .await;
            return Ok(ActorResult::Boolean(!active));
        }
        ActorOperation::BrowserDownloadFail { params } => {
            engine
                .manager
                .fail_browser_download(&params.task_id, &params.error, params.cancelled)
                .await
                .map_err(ActorError::Operation)?;
            return Ok(ActorResult::Unit);
        }
        ActorOperation::SeedLocal {
            path,
            torrent_bytes,
            options,
        } => {
            #[cfg(feature = "bt")]
            {
                use fluxdown_engine::bt_local_seed::{LocalSeedError, plan_local_seed};
                let local_error = |error: LocalSeedError| match error {
                    LocalSeedError::InvalidArgument(message) => {
                        ActorError::InvalidArgument(message)
                    }
                    LocalSeedError::Operation(message) => ActorError::Operation(message),
                    error @ LocalSeedError::Duplicate { .. } => {
                        ActorError::Operation(error.to_string())
                    }
                };
                let plan = plan_local_seed(std::path::Path::new(&path), torrent_bytes)
                    .map_err(local_error)?;
                let queue_id = resolve_queue_id(&engine.db, String::new()).await?;
                let created = engine
                    .manager
                    .create_local_seed(
                        plan,
                        queue_id,
                        fluxdown_engine::bt_local_seed::LocalSeedOptions {
                            unlimited: options.unlimited,
                            super_seeding: options.super_seeding,
                            skip_check: options.skip_check,
                        },
                    )
                    .await;
                return match created {
                    Ok(task_id) => Ok(ActorResult::SeedLocal(
                        fluxdown_protocol::SeedLocalResultDto {
                            task_id,
                            duplicate: false,
                            existing_name: String::new(),
                            torrent_path: String::new(),
                        },
                    )),
                    Err(LocalSeedError::Duplicate { task_id, name }) => Ok(ActorResult::SeedLocal(
                        fluxdown_protocol::SeedLocalResultDto {
                            task_id,
                            duplicate: true,
                            existing_name: name,
                            torrent_path: String::new(),
                        },
                    )),
                    Err(error) => Err(local_error(error)),
                };
            }
            #[cfg(not(feature = "bt"))]
            {
                let _ = (path, torrent_bytes, options);
                return Err(ActorError::InvalidArgument(
                    UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                ));
            }
        }
        ActorOperation::BtStatus { task_id } => {
            #[cfg(feature = "bt")]
            {
                use fluxdown_engine::bt_local_seed::LocalSeedError;
                let view =
                    engine
                        .manager
                        .bt_status(&task_id)
                        .await
                        .map_err(|error| match error {
                            LocalSeedError::InvalidArgument(message) => {
                                ActorError::InvalidArgument(message)
                            }
                            other => ActorError::Operation(other.to_string()),
                        })?;
                return Ok(ActorResult::BtStatus(Box::new(bt_status_to_dto(view))));
            }
            #[cfg(not(feature = "bt"))]
            {
                let _ = task_id;
                return Err(ActorError::InvalidArgument(
                    UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                ));
            }
        }
        ActorOperation::BtPortStatus => {
            #[cfg(feature = "bt")]
            {
                let view = engine.manager.bt_port_status();
                return Ok(ActorResult::BtPortStatus(Box::new(bt_port_status_to_dto(
                    view,
                ))));
            }
            // 没有 BT 后端的构建：会话永不运行。
            #[cfg(not(feature = "bt"))]
            {
                return Ok(ActorResult::BtPortStatus(Box::default()));
            }
        }
        ActorOperation::ReannounceTask { task_id } => {
            #[cfg(feature = "bt")]
            {
                engine
                    .manager
                    .reannounce_task(&task_id)
                    .await
                    .map_err(bt_task_op_error)?;
            }
            #[cfg(not(feature = "bt"))]
            {
                let _ = task_id;
                return Err(ActorError::InvalidArgument(
                    UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                ));
            }
        }
        ActorOperation::AddTaskWebSeed { task_id, url } => {
            #[cfg(feature = "bt")]
            {
                engine
                    .manager
                    .add_bt_web_seed(&task_id, &url)
                    .await
                    .map_err(bt_task_op_error)?;
            }
            #[cfg(not(feature = "bt"))]
            {
                let _ = (task_id, url);
                return Err(ActorError::InvalidArgument(
                    UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                ));
            }
        }
        ActorOperation::BtTaskFiles { task_id } => {
            #[cfg(feature = "bt")]
            {
                let view = engine
                    .manager
                    .bt_task_files(&task_id)
                    .await
                    .map_err(bt_task_op_error)?;
                return Ok(ActorResult::BtFiles(Box::new(
                    fluxdown_protocol::BtFilesDto {
                        editable: view.editable,
                        files: view
                            .files
                            .into_iter()
                            .map(|file| fluxdown_protocol::BtTaskFileDto {
                                index: file.index,
                                path: file.path,
                                size: file.size,
                                downloaded: file.downloaded,
                                priority: file.priority,
                            })
                            .collect(),
                    },
                )));
            }
            #[cfg(not(feature = "bt"))]
            {
                let _ = task_id;
                return Err(ActorError::InvalidArgument(
                    UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                ));
            }
        }
        ActorOperation::SetTaskFilePriorities {
            task_id,
            priorities,
        } => {
            #[cfg(feature = "bt")]
            {
                engine
                    .manager
                    .set_task_file_priorities(&task_id, &priorities)
                    .await
                    .map_err(bt_task_op_error)?;
                // 选择变了任务大小也变：补一次快照让客户端看到新的总量。
                engine.manager.send_tasks_snapshot().await;
            }
            #[cfg(not(feature = "bt"))]
            {
                let _ = (task_id, priorities);
                return Err(ActorError::InvalidArgument(
                    UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                ));
            }
        }
        ActorOperation::RenameBtFile {
            task_id,
            index,
            path,
        } => {
            #[cfg(feature = "bt")]
            {
                engine
                    .manager
                    .rename_bt_file(&task_id, index, &path)
                    .await
                    .map_err(bt_task_op_error)?;
            }
            #[cfg(not(feature = "bt"))]
            {
                let _ = (task_id, index, path);
                return Err(ActorError::InvalidArgument(
                    UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                ));
            }
        }
        ActorOperation::RecheckTask { task_id } => {
            #[cfg(feature = "bt")]
            {
                engine
                    .manager
                    .recheck_bt_task(&task_id)
                    .await
                    .map_err(bt_task_op_error)?;
            }
            #[cfg(not(feature = "bt"))]
            {
                let _ = task_id;
                return Err(ActorError::InvalidArgument(
                    UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                ));
            }
        }
        ActorOperation::Ed2kStatus { task_id } => {
            #[cfg(feature = "ed2k")]
            {
                use fluxdown_engine::ed2k::status::StatusError;
                let view =
                    engine
                        .manager
                        .ed2k_status(&task_id)
                        .await
                        .map_err(|error| match error {
                            StatusError::InvalidArgument(message) => {
                                ActorError::InvalidArgument(message)
                            }
                            StatusError::Operation(message) => ActorError::Operation(message),
                        })?;
                return Ok(ActorResult::Ed2kStatus(Box::new(ed2k_status_to_dto(view))));
            }
            #[cfg(not(feature = "ed2k"))]
            {
                let _ = task_id;
                return Err(ActorError::InvalidArgument(
                    UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                ));
            }
        }
        ActorOperation::CreateTasks {
            batch_id,
            common,
            items,
            category_route,
        } => {
            let common = *common;
            let proxy_url = checked_proxy_url(&common.proxy_url)?;
            let save_dir = resolve_save_dir(&engine.db, common.save_dir).await?;
            let queue_id = resolve_queue_id(&engine.db, common.queue_id).await?;
            let extra_headers = common.headers.unwrap_or_default();
            let engine_route =
                category_route.map(fluxdown_engine_protocol::category_route_to_engine);
            let specs = items
                .into_iter()
                .map(|item| NewTaskSpec {
                    url: item.url,
                    save_dir: save_dir.clone(),
                    file_name: item.file_name,
                    name_hint: item.name_hint.unwrap_or_default(),
                    name_is_hint: item.name_is_hint,
                    segments: common.segments,
                    cookies: common.cookies.clone(),
                    referrer: common.referrer.clone(),
                    proxy_url: proxy_url.clone(),
                    user_agent: common.user_agent.clone(),
                    queue_id: queue_id.clone(),
                    checksum: item.checksum,
                    hls_hint: item.hls_hint,
                    ignore_tls_errors: common.ignore_tls_errors,
                    extra_headers: extra_headers.clone(),
                    start_paused: common.start_paused,
                    http_user: common.http_user.clone(),
                    http_password: common.http_password.clone(),
                    save_site_auth: common.save_site_auth,
                    category_route: engine_route.clone(),
                    ..Default::default()
                })
                .collect();
            let outcomes = engine
                .manager
                .create_tasks_batch(&batch_id, specs)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            return Ok(ActorResult::CreatedMany(
                outcomes.into_iter().map(create_task_outcome).collect(),
            ));
        }
        ActorOperation::PauseTask { task_id } => engine.manager.pause_task(&task_id).await,
        ActorOperation::ResumeTask { task_id } => {
            // BT 被禁用时恢复 BT 任务会被引擎静默拒绝（任务保持原状）；
            // 在此显式回报原因，客户端才不会收到无信息的 `ok`。
            let rejected = engine
                .manager
                .bt_disabled_resume_rejections(std::slice::from_ref(&task_id))
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            if !rejected.is_empty() {
                return Err(ActorError::InvalidArgument(BT_DISABLED_MESSAGE.to_owned()));
            }
            engine.manager.resume_task(&task_id).await;
        }
        ActorOperation::SaveHtmlResponse { task_id } => {
            let task_id = engine
                .manager
                .save_html_response(&task_id)
                .await
                .map_err(|error| match error.as_str() {
                    "not-found" => ActorError::NotFound,
                    "not-an-html-failure" | "browser-request-unavailable" => {
                        ActorError::TaskStateConflict(error)
                    }
                    _ => ActorError::Operation(error),
                })?;
            return Ok(ActorResult::Created(task_id));
        }
        ActorOperation::RenameTask { task_id, file_name } => engine
            .manager
            .rename_task(&task_id, &file_name)
            .await
            .map_err(|error| match error.as_str() {
                "file-clear-pending" => ActorError::TaskFileClearPending,
                _ => ActorError::Operation(error),
            })?,
        ActorOperation::ChangeTaskUrl {
            task_id,
            url,
            audio_url,
        } => engine
            .manager
            .change_task_url(&task_id, &url, audio_url.as_deref())
            .await
            .map_err(|error| match error.as_str() {
                fluxdown_engine::download_manager::CHANGE_URL_CREDENTIAL_ORIGIN_ERROR => {
                    ActorError::ChangeUrlCredentialOrigin
                }
                fluxdown_engine::download_manager::CHANGE_URL_CHECKPOINT_ERROR => {
                    ActorError::ChangeUrlCheckpoint
                }
                _ => ActorError::Operation(error),
            })?,
        ActorOperation::RenewOfflineTask(params) => {
            fn source(
                source: fluxdown_protocol::daemon::OfflineDeliverySource,
            ) -> fluxdown_engine::model::OfflineDeliverySource {
                fluxdown_engine::model::OfflineDeliverySource {
                    url: source.url,
                    headers: source.headers,
                    domain: source.domain.map(|domain| {
                        fluxdown_engine::model::OfflineDeliveryDomain { id: domain.id }
                    }),
                }
            }
            let params = *params;
            let outcome = engine
                .manager
                .renew_offline_delivery(
                    &params.task_id,
                    params.expected_failure_revision.ok_or_else(|| {
                        ActorError::Operation("offline-failure-revision-required".into())
                    })?,
                    params.primary.map(source),
                    params.audio.map(source),
                )
                .await
                .map_err(ActorError::Operation)?;
            match outcome {
                OfflineRenewalOutcome::Renewed => {}
                OfflineRenewalOutcome::PublicationBusy => {
                    return Err(ActorError::OfflinePublicationBusy);
                }
                OfflineRenewalOutcome::TaskBusy => return Err(ActorError::OfflineTaskBusy),
                OfflineRenewalOutcome::TargetChanged => {
                    return Err(ActorError::OfflineTargetChanged);
                }
            }
        }
        ActorOperation::SetTaskSegments { task_id, segments } => {
            let updated = engine
                .manager
                .set_task_segments(&task_id, segments)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            if !updated {
                return Err(ActorError::NotFound);
            }
            // 线程数只在任务编辑和 eD2K 详情里读取，不是 TaskDto 字段。重连自行发布进度。
        }
        ActorOperation::SetTaskProxy { task_id, proxy_url } => {
            engine
                .manager
                .set_task_proxy(&task_id, &proxy_url)
                .await
                .map_err(|error| match error.as_str() {
                    "not-found" => ActorError::NotFound,
                    "task-completed" => ActorError::TaskStateConflict(error),
                    "invalid-proxy" | "protocol-unsupported" => ActorError::InvalidArgument(error),
                    _ => ActorError::Operation(error),
                })?;
            refresh_task_settings(&engine.db, events, &task_id).await;
        }
        ActorOperation::SetTaskPiecePicking {
            task_id,
            sequential,
            first_last_pieces_first,
        } => {
            let updated = engine
                .manager
                .set_task_piece_picking(&task_id, sequential, first_last_pieces_first)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            if !updated {
                return Err(ActorError::NotFound);
            }
            refresh_task_settings(&engine.db, events, &task_id).await;
        }
        ActorOperation::SetTaskBtLimits {
            task_id,
            download_limit_bps,
            upload_limit_bps,
        } => {
            let updated = engine
                .manager
                .set_task_bt_limits(&task_id, download_limit_bps, upload_limit_bps)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            if !updated {
                return Err(ActorError::NotFound);
            }
            refresh_task_settings(&engine.db, events, &task_id).await;
        }
        ActorOperation::SetTaskSuperSeeding { task_id, enabled } => {
            let updated = engine
                .manager
                .set_task_super_seeding(&task_id, enabled)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            if !updated {
                return Err(ActorError::NotFound);
            }
            refresh_task_settings(&engine.db, events, &task_id).await;
        }
        ActorOperation::DeleteTask {
            task_id,
            delete_files,
        } => {
            let result = engine.manager.delete_task(&task_id, delete_files).await;
            // 失败时任务也已被取消 / 移出排队，同样推送快照。
            engine.manager.send_tasks_snapshot().await;
            result.map_err(delete_task_error)?;
        }
        ActorOperation::ClearTaskFile { task_id } => {
            engine
                .manager
                .clear_task_file(&task_id)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
        }
        ActorOperation::RestartMissingFile { task_id, fallback } => {
            return restart_task_file(engine, &task_id, fallback).await;
        }
        ActorOperation::PauseAll => {
            let mut ids = engine
                .db
                .pause_all_task_ids()
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            ids.extend(engine.manager.retry_pending_task_ids());
            // 重建连接 flush 窗口内的任务库里已是暂停态，不在上面的列表里。
            ids.extend(engine.manager.pending_resume_task_ids());
            engine.manager.batch_pause_all(&ids).await;
        }
        ActorOperation::PauseTasks { task_ids } => {
            let ids = existing_task_ids(&engine.db, task_ids).await?;
            engine.manager.pause_selected(&ids).await;
        }
        ActorOperation::ResumeTasks { task_ids } => {
            let ids = existing_task_ids(&engine.db, task_ids).await?;
            // 批量语义：BT 禁用时 BT 任务被跳过、其余照常恢复；但整批都被拒
            // 时必须回报原因，否则用户只看到「成功」而什么都没发生。
            let rejected = engine
                .manager
                .bt_disabled_resume_rejections(&ids)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            if !ids.is_empty() && rejected.len() == ids.len() {
                return Err(ActorError::InvalidArgument(BT_DISABLED_MESSAGE.to_owned()));
            }
            engine.manager.batch_resume(&ids).await;
        }
        ActorOperation::DeleteTasks {
            task_ids,
            delete_files,
        } => {
            let ids = existing_task_ids(&engine.db, task_ids).await?;
            // 删除事实由 delete_tasks_batch 经 TasksDeleted 发布：大批量删除不再逐块推全量快照。
            batch_delete_result(engine.manager.delete_tasks_batch(&ids, delete_files).await)?;
        }
        ActorOperation::CleanUnfinishedTasks { task_ids } => {
            let ids = existing_task_ids(&engine.db, task_ids).await?;
            let deleted = batch_delete_result(engine.manager.delete_unfinished_tasks(&ids).await)?;
            return Ok(ActorResult::CleanedUnfinished(deleted));
        }
        ActorOperation::ResumeAll => {
            engine.manager.resume_all_eligible().await;
        }
        ActorOperation::RescanFiles => {
            engine.manager.spawn_file_scan();
            engine.manager.purge_expired_completed_records(false).await;
        }
        ActorOperation::SetTaskSeedLimits {
            task_id,
            ratio_limit_milli,
            post_ratio_limit_milli,
            seed_time_limit_minutes,
            inactive_time_limit_minutes,
            upload_limit_bps,
        } => {
            engine
                .manager
                .set_task_seed_limits(
                    &task_id,
                    ratio_limit_milli,
                    post_ratio_limit_milli,
                    seed_time_limit_minutes,
                    inactive_time_limit_minutes,
                    upload_limit_bps,
                )
                .await;
            refresh_task_settings(&engine.db, events, &task_id).await;
        }
        ActorOperation::CreateQueue {
            name,
            speed_limit_kbps,
            upload_limit_kbps,
            max_concurrent,
            default_save_dir,
            default_segments,
            default_user_agent,
        } => {
            engine
                .manager
                .create_queue(
                    name,
                    speed_limit_kbps,
                    upload_limit_kbps,
                    max_concurrent,
                    default_save_dir,
                    default_segments,
                    default_user_agent,
                )
                .await
        }
        ActorOperation::UpdateQueue {
            queue_id,
            name,
            speed_limit_kbps,
            upload_limit_kbps,
            max_concurrent,
            default_save_dir,
            default_segments,
            default_user_agent,
        } => {
            engine
                .manager
                .update_queue(
                    queue_id,
                    name,
                    speed_limit_kbps,
                    upload_limit_kbps,
                    max_concurrent,
                    default_save_dir,
                    default_segments,
                    default_user_agent,
                )
                .await
        }
        ActorOperation::DeleteQueue { queue_id } => {
            engine.manager.delete_queue(queue_id).await;
            repair_default_queue(engine, events).await;
        }
        ActorOperation::StartQueue { queue_id } => engine.manager.start_queue(queue_id).await,
        ActorOperation::StopQueue { queue_id } => engine.manager.stop_queue(queue_id).await,
        ActorOperation::SetQueueSchedule {
            queue_id,
            enabled,
            start_time,
            stop_time,
            days,
        } => {
            engine
                .manager
                .set_queue_schedule(queue_id, enabled, start_time, stop_time, days)
                .await
        }
        ActorOperation::ReorderQueue { queue_id, task_ids } => {
            engine.manager.reorder_queue_tasks(queue_id, task_ids).await
        }
        ActorOperation::MoveToQueue { task_id, queue_id } => engine
            .manager
            .move_task_to_queue(task_id, queue_id)
            .await
            .map_err(|error| match error.as_str() {
                "edit-busy" => {
                    ActorError::TaskStateConflict("The task's files are being moved.".into())
                }
                _ => ActorError::Operation(error),
            })?,
        ActorOperation::Boost { task_id } => engine
            .manager
            .set_priority_task(task_id)
            .await
            .map_err(boost_error)?,
        ActorOperation::PatchConfig {
            expected_revision,
            values,
        } => {
            let snapshot = patch_config(engine, events, expected_revision, values).await?;
            return Ok(ActorResult::Config(snapshot));
        }
        ActorOperation::SetThrottleOverride {
            download_limit_bytes,
            upload_limit_bytes,
        } => {
            if engine
                .manager
                .set_throttle_override(download_limit_bytes, upload_limit_bytes)
            {
                events.download_policy_changed();
            }
        }
        ActorOperation::ClearConnPolicy => {
            return Ok(ActorResult::ConnPolicy(
                clear_conn_policy(engine, events).await?,
            ));
        }
        ActorOperation::SiteAuthDelete { site } => {
            return Ok(ActorResult::SiteAuth(
                delete_site_auth(&engine.db, &site).await?,
            ));
        }
        ActorOperation::SiteAuthSave { site, user, pass } => {
            return Ok(ActorResult::SiteAuthEntry(
                upsert_site_auth(&engine.db, site, user, pass).await?,
            ));
        }
        ActorOperation::SiteAuthClear => {
            return Ok(ActorResult::SiteAuth(
                save_site_auth(&engine.db, &BTreeMap::new()).await?,
            ));
        }
        ActorOperation::CdnReportsPeek => return cdn_reports_peek(engine).await,
        ActorOperation::CdnReportsAck { batch_id } => {
            let acknowledged = engine
                .db
                .ack_cdn_report_lease(&batch_id)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            return Ok(ActorResult::Boolean(acknowledged));
        }
        ActorOperation::CdnConfigApply { values } => {
            apply_cdn_config(engine, values).await?;
        }
        ActorOperation::MigrationLinkExport => {
            return Ok(ActorResult::LinkMigration(
                link_migration_export(engine).await?,
            ));
        }
        ActorOperation::MigrationLinkAck { revision } => {
            migration_ack(engine, "daemon_migration_link_acked", revision).await?;
        }
        ActorOperation::MigrationGatewayExport => {
            return Ok(ActorResult::GatewayMigration(
                gateway_migration_export(engine).await?,
            ));
        }
        ActorOperation::MigrationGatewayAck { revision } => {
            migration_ack(engine, "daemon_migration_gateway_acked", revision).await?;
        }
        ActorOperation::CreateGroup { spec } => {
            let mut spec = *spec;
            // 成员直链与单建任务同一道协议闸门：落库前整组拒绝，不留下半个组。
            for url in spec
                .items
                .iter()
                .map(|item| item.url.as_str())
                .filter(|url| !url.is_empty())
            {
                if engine.manager.rejects_new_bt_task(url, &[]) {
                    return Err(ActorError::InvalidArgument(BT_DISABLED_MESSAGE.to_owned()));
                }
                if rejects_unsupported_protocol(url) {
                    return Err(ActorError::InvalidArgument(
                        UNSUPPORTED_PROTOCOL_MESSAGE.to_owned(),
                    ));
                }
            }
            spec.proxy_url = checked_proxy_url(&spec.proxy_url)?;
            spec.queue_id = resolve_queue_id(&engine.db, spec.queue_id).await?;
            let created = engine
                .manager
                .create_task_group(spec)
                .await
                .ok_or_else(|| ActorError::Operation("failed to persist group".to_owned()))?;
            return Ok(ActorResult::GroupCreated(created));
        }
        ActorOperation::PauseGroup { group_id } => engine.manager.pause_group(&group_id).await,
        ActorOperation::ResumeGroup { group_id } => engine.manager.resume_group(&group_id).await,
        ActorOperation::DeleteGroup {
            group_id,
            delete_files,
        } => {
            batch_delete_result(engine.manager.delete_group(&group_id, delete_files).await)?;
        }
        #[cfg(feature = "plugins")]
        ActorOperation::ResolvePreview { .. } => unreachable!("handled off actor"),
        #[cfg(feature = "plugins")]
        ActorOperation::ResolveSource(_) => unreachable!("handled off actor"),
        #[cfg(feature = "bt")]
        ActorOperation::FetchTorrentUrl(_) => unreachable!("handled off actor"),
        ActorOperation::RssCategoryRoute(route) => {
            engine.manager.rss_categories =
                Some(fluxdown_engine_protocol::category_route_to_engine(route));
            return Ok(ActorResult::Boolean(true));
        }
        ActorOperation::RssRefresh { .. } | ActorOperation::RssItemAction { .. }
            if engine.manager.rss_categories.is_none() =>
        {
            return Err(ActorError::Conflict(
                "subscription settings not ready".into(),
            ));
        }
        ActorOperation::RssTransfer(params) => {
            return engine
                .manager
                .rss
                .transfer(params)
                .await
                .map(ActorResult::RssTransfer)
                .map_err(|error| match error {
                    fluxdown_engine::error::DbError::InvalidConfig(_) => {
                        ActorError::InvalidArgument("invalidTransfer".into())
                    }
                    _ => ActorError::Operation("subscription transfer failed".into()),
                });
        }
        ActorOperation::RssListSources => {
            engine.manager.rss.load().await;
            return Ok(ActorResult::RssSources(
                engine.manager.rss.sources().to_vec(),
            ));
        }
        ActorOperation::RssCreate {
            source,
            synced_position,
            sync_only,
        } => {
            if sync_only && fluxdown_engine::subscription_local::is_local(source.provider_id.trim())
            {
                return Err(ActorError::Conflict("device-only subscription".into()));
            }
            let id = engine
                .manager
                .create_rss_source(*source, synced_position)
                .await
                .ok_or_else(|| ActorError::InvalidArgument("RSS URL is required".to_owned()))?;
            return Ok(ActorResult::Created(id));
        }
        ActorOperation::RssUpdate {
            source,
            synced_position,
            sync_only,
        } => {
            if sync_only
                && (fluxdown_engine::subscription_local::is_local(source.provider_id.trim())
                    || engine.manager.rss.sources().iter().any(|s| {
                        s.source_id == source.source_id
                            && fluxdown_engine::subscription_local::is_local(&s.provider_id)
                    }))
            {
                return Err(ActorError::Conflict("device-only subscription".into()));
            }
            let refresh = (source.enabled
                && !sync_only
                && engine
                    .manager
                    .rss
                    .source(&source.source_id)
                    .is_some_and(|old| {
                        !old.enabled
                            || old.provider_config != source.provider_config
                            || old.url != source.url
                    }))
            .then(|| source.source_id.clone());
            let updated = engine
                .manager
                .rss
                .update_source(*source, synced_position)
                .await
                .map_err(|error| match error {
                    fluxdown_engine::error::DbError::InvalidConfig(message)
                        if message == "remoteExpired" =>
                    {
                        ActorError::InvalidArgument(message)
                    }
                    other => ActorError::Operation(format!("{other:#}")),
                })?;
            if updated && let Some(id) = refresh {
                engine.manager.schedule_rss_refresh(&id);
            }
            return Ok(ActorResult::Boolean(updated));
        }
        ActorOperation::RssDisable(id) => {
            let disabled = engine
                .manager
                .rss
                .disable_source(&id)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
            return Ok(ActorResult::Boolean(disabled));
        }
        ActorOperation::RssReorder(source_ids) => {
            if !engine
                .manager
                .rss
                .reorder_sources(&source_ids)
                .await
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?
            {
                return Err(ActorError::Conflict(
                    "RSS source list has changed".to_owned(),
                ));
            }
        }
        ActorOperation::RssDelete {
            source_id,
            sync_only,
        } => {
            if sync_only
                && engine.manager.rss.sources().iter().any(|s| {
                    s.source_id == source_id
                        && fluxdown_engine::subscription_local::is_local(&s.provider_id)
                })
            {
                return Err(ActorError::Conflict("device-only subscription".into()));
            }
            return Ok(ActorResult::Boolean(
                engine.manager.rss.delete_source(&source_id).await,
            ));
        }
        ActorOperation::RssRefresh { source_id } => {
            use fluxdown_engine::rss::RssRefreshOutcome;
            // 已在抓取中同样算成功：结果稍后经 RSS 事件到达，只有订阅不存在才是 NotFound。
            return Ok(ActorResult::Boolean(!matches!(
                engine.manager.refresh_rss_source(&source_id),
                RssRefreshOutcome::NotFound
            )));
        }
        ActorOperation::RssItemAction {
            source_id,
            guids,
            action,
        } => match action.as_str() {
            "download" => {
                let (done, pending) =
                    Box::pin(engine.manager.download_rss_items(&source_id, &guids)).await;
                return Ok(ActorResult::RssDownloads(done, pending));
            }
            "ignore" if guids.len() == 1 => {
                engine.manager.rss.ignore_item(&source_id, &guids[0]).await
            }
            "readAll" => engine.manager.rss.mark_all_read(&source_id).await,
            _ => {
                return Err(ActorError::InvalidArgument(
                    "unknown RSS item action".to_owned(),
                ));
            }
        },
        ActorOperation::RefreshTrackerSubscription
        | ActorOperation::RefreshEd2kServerSubscription
        | ActorOperation::RefreshEd2kNodes
        | ActorOperation::Ed2kIdCheck { .. }
        | ActorOperation::Ed2kKadBootstrap { .. }
        | ActorOperation::RssValidate { .. }
        | ActorOperation::LinkProbe { .. }
        | ActorOperation::VerifyTask { .. }
        | ActorOperation::TorrentShare { .. }
        | ActorOperation::HashTask { .. }
        | ActorOperation::WebhookTest { .. }
        | ActorOperation::TestProxy { .. }
        | ActorOperation::MeasureRoutes { .. }
        | ActorOperation::BrowserDownloadComplete { .. }
        | ActorOperation::MoveTaskStorage { .. } => unreachable!("handled off actor"),
        ActorOperation::EditTask(_) => {
            return Err(ActorError::Operation(
                "task property saves require deferred dispatch".to_owned(),
            ));
        }
        ActorOperation::WebhookDeliveries => {
            return Ok(ActorResult::WebhookDeliveries(engine.webhook_deliveries()));
        }
        ActorOperation::WebhookClear => {
            engine.clear_webhook_deliveries().await;
            events.publish(fluxdown_protocol::DaemonEvent::WebhooksCleared);
        }
        ActorOperation::WebhookSimulate => {
            return Ok(ActorResult::WebhookSimulation(
                engine.simulate_webhook_event(),
            ));
        }
    }
    Ok(ActorResult::Unit)
}

async fn link_migration_export(
    engine: &Engine,
) -> Result<fluxdown_protocol::LinkMigrationExport, ActorError> {
    ensure_migration_available(engine, "daemon_migration_link_acked").await?;
    let identity = engine
        .db
        .get_config("link.identity_secret")
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .map_or(serde_json::Value::Null, serde_json::Value::String);
    let roster = engine
        .db
        .link_load_devices()
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .into_iter()
        .map(|row| {
            serde_json::json!({
                "fingerprint": row.fingerprint,
                "identityPubB64": base64::engine::general_purpose::STANDARD.encode(row.identity_pub),
                "name": row.name,
                "platform": row.platform,
                "linkSecretB64": base64::engine::general_purpose::STANDARD.encode(row.link_secret),
                "candidatesJson": row.candidates_json,
                "pairedAt": row.paired_at,
                "lastSeenAt": row.last_seen_at,
            })
        })
        .collect();
    Ok(fluxdown_protocol::LinkMigrationExport {
        revision: 1,
        identity,
        roster,
    })
}

async fn gateway_migration_export(
    engine: &Engine,
) -> Result<fluxdown_protocol::GatewayMigrationExport, ActorError> {
    ensure_migration_available(engine, "daemon_migration_gateway_acked").await?;
    let config = engine
        .db
        .get_all_config()
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    let enabled = |key: &str| config.get(key).is_some_and(|value| value == "true");
    Ok(fluxdown_protocol::GatewayMigrationExport {
        revision: 1,
        takeover_enabled: enabled("local_server_takeover_enabled"),
        jsonrpc_enabled: enabled("local_server_jsonrpc_enabled"),
        api_enabled: enabled("local_server_api_enabled"),
        mcp_enabled: enabled("local_server_mcp_enabled"),
        cors_enabled: enabled("local_server_cors_allow_all"),
        user_token_configured: config
            .get("local_server_token")
            .is_some_and(|value| !value.is_empty()),
        user_token: config
            .get("local_server_token")
            .cloned()
            .unwrap_or_default(),
    })
}

async fn ensure_migration_available(engine: &Engine, marker: &str) -> Result<(), ActorError> {
    let acknowledged = engine
        .db
        .get_config(marker)
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .is_some_and(|value| value == "1");
    if acknowledged {
        Err(ActorError::NotFound)
    } else {
        Ok(())
    }
}

async fn migration_ack(engine: &Engine, marker: &str, revision: u64) -> Result<(), ActorError> {
    if revision != 1 {
        return Err(ActorError::InvalidArgument(
            "migration revision does not match export".to_owned(),
        ));
    }
    ensure_migration_available(engine, marker).await?;
    engine
        .db
        .set_config(marker, "1")
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))
}

/// 以库里最新的公开配置广播 `ConfigChanged`（用户配置 revision 不变）。宿主自己写入的只读键
/// （订阅缓存、条数、更新时间）只有经它才到达已连接的客户端。
fn publish_public_config(all: &HashMap<String, String>, events: &crate::event_hub::DaemonEventHub) {
    events.publish(fluxdown_protocol::DaemonEvent::ConfigChanged(
        fluxdown_protocol::DaemonConfigSnapshot {
            revision: all
                .get("daemon_config_revision")
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0),
            values: crate::config::public_config_values(all),
        },
    ));
}

/// 订阅刷新落库后把新的缓存 / 更新时间推给客户端；读库失败只记日志（数据已落库，
/// 客户端下次取快照时仍会看到）。
#[cfg(any(feature = "bt", feature = "ed2k"))]
async fn publish_subscription_config(engine: &Engine, events: &crate::event_hub::DaemonEventHub) {
    match engine.db.get_all_config().await {
        Ok(all) => publish_public_config(&all, events),
        Err(error) => {
            tracing::warn!(%error, "config read failed after subscription refresh; clients keep the previous snapshot");
        }
    }
}

/// 删除队列后把悬空的 `default_queue_id` 改回主队列并广播新配置（revision 随之推进）。
/// 失败只记日志：队列已删除，新建任务仍由 [`resolve_queue_id`] 回退主队列，下次启动会再修一次。
async fn repair_default_queue(engine: &Engine, events: &crate::event_hub::DaemonEventHub) {
    match engine.db.repair_default_queue().await {
        Ok(Some(_)) => {}
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%error, "default queue repair failed after queue deletion");
            return;
        }
    }
    match engine.db.get_all_config().await {
        Ok(all) => publish_public_config(&all, events),
        Err(error) => {
            tracing::warn!(%error, "config read failed after default queue repair; clients keep the previous snapshot");
        }
    }
}

/// 停机前等在途的浏览器下载归档落位：取消会让已下完的文件在重启后变成未完成。到时限仍没完的才
/// 取消，否则它会在引擎停下之后落位，没人再把任务记为完成。
async fn finish_browser_archives(
    engine: &mut Engine,
    events: &crate::event_hub::DaemonEventHub,
    maintenance_tx: &mpsc::UnboundedSender<MaintenanceEvent>,
    maintenance_rx: &mut mpsc::UnboundedReceiver<MaintenanceEvent>,
) {
    let deadline = tokio::time::Instant::now() + ARCHIVE_STOP_BUDGET;
    while engine.manager.is_archiving() {
        match tokio::time::timeout_at(deadline, maintenance_rx.recv()).await {
            Ok(Some(event @ MaintenanceEvent::BrowserArchived { .. })) => {
                commit_maintenance(event, engine, events, maintenance_tx).await;
            }
            // 其余后台维护不在停机期间提交。
            Ok(Some(_)) => {}
            Ok(None) => return,
            Err(_) => {
                tracing::warn!("browser download archive did not finish before shutdown");
                engine
                    .manager
                    .abandon_browser_archives(ARCHIVE_ABANDON_BUDGET)
                    .await;
                return;
            }
        }
    }
}

async fn commit_maintenance(
    event: MaintenanceEvent,
    engine: &mut Engine,
    #[cfg_attr(not(any(feature = "bt", feature = "ed2k")), allow(unused_variables))]
    events: &crate::event_hub::DaemonEventHub,
    #[cfg_attr(not(feature = "bt"), allow(unused_variables))]
    maintenance_tx: &mpsc::UnboundedSender<MaintenanceEvent>,
) {
    match event {
        MaintenanceEvent::BrowserArchived { outcome, ack } => {
            let result = engine
                .manager
                .finish_browser_archive(outcome)
                .await
                .map(|task| {
                    ActorResult::Task(Box::new(fluxdown_engine_protocol::task_info_to_dto(task)))
                })
                .map_err(ActorError::Operation);
            task_edit::reply(ack, result);
        }
        #[cfg(feature = "bt")]
        MaintenanceEvent::Tracker { outcome, ack } => {
            let result = commit_tracker_refresh(outcome, engine).await;
            if result.as_ref().is_ok_and(|response| response.success) {
                publish_subscription_config(engine, events).await;
            }
            if let Err(result) = ack.send(result.map(ActorResult::TrackerRefresh)) {
                match result {
                    Err(ActorError::Operation(error)) => {
                        tracing::warn!(%error, "tracker refresh commit failed after caller disconnected");
                    }
                    _ => {
                        tracing::debug!("tracker refresh commit caller disconnected before result")
                    }
                }
            }
        }
        #[cfg(feature = "ed2k")]
        MaintenanceEvent::Ed2kNodes { outcome, ack } => {
            let result = commit_ed2k_nodes(outcome, engine).await;
            if result.as_ref().is_ok_and(|response| response.success) {
                publish_subscription_config(engine, events).await;
            }
            if let Err(result) = ack.send(result.map(ActorResult::Ed2kNodesRefresh)) {
                match result {
                    Err(ActorError::Operation(error)) => {
                        tracing::warn!(%error, "ED2K nodes commit failed after caller disconnected");
                    }
                    _ => tracing::debug!("ED2K nodes commit caller disconnected before result"),
                }
            }
        }
        #[cfg(feature = "ed2k")]
        MaintenanceEvent::Ed2kKadBootstrap { report, ack } => {
            let result = commit_ed2k_kad_bootstrap(report, engine, events).await;
            if let Err(result) =
                ack.send(result.map(|dto| ActorResult::Ed2kKadBootstrap(Box::new(dto))))
            {
                match result {
                    Err(ActorError::Operation(error)) => {
                        tracing::warn!(%error, "Kad bootstrap commit failed after caller disconnected");
                    }
                    _ => tracing::debug!("Kad bootstrap commit caller disconnected before result"),
                }
            }
        }
        #[cfg(feature = "ed2k")]
        MaintenanceEvent::Ed2k { outcome, ack } => {
            let result = commit_ed2k_refresh(outcome, engine).await;
            if result.as_ref().is_ok_and(|response| response.success) {
                publish_subscription_config(engine, events).await;
            }
            if let Err(result) = ack.send(result.map(ActorResult::Ed2kRefresh)) {
                match result {
                    Err(ActorError::Operation(error)) => {
                        tracing::warn!(%error, "ED2K refresh commit failed after caller disconnected");
                    }
                    _ => tracing::debug!("ED2K refresh commit caller disconnected before result"),
                }
            }
        }
        MaintenanceEvent::FileHash { outcome, ack } => {
            let result = engine
                .manager
                .commit_file_hash(outcome)
                .await
                .map(|result| {
                    ActorResult::TaskHash(fluxdown_protocol::TaskHashResult {
                        file_hash: result.file_hash,
                        matches: result.matches,
                    })
                })
                .map_err(file_hash_error);
            if ack.send(result).is_err() {
                tracing::debug!("file hash caller disconnected before result");
            }
        }
        #[cfg(feature = "bt")]
        MaintenanceEvent::BtMoveRetry(request) => {
            start_bt_move(engine, maintenance_tx, request).await;
        }
        #[cfg(feature = "bt")]
        MaintenanceEvent::BtMoveDone { outcome, ack } => {
            let result = engine
                .manager
                .finish_bt_move(outcome)
                .await
                .map(|()| ActorResult::Unit)
                .map_err(bt_task_op_error);
            if let Err(result) = ack.send(result) {
                match result {
                    Err(error) => {
                        tracing::warn!(%error, "storage move failed after caller disconnected");
                    }
                    Ok(_) => tracing::debug!("storage move caller disconnected before result"),
                }
            }
        }
        MaintenanceEvent::TaskEditWait(pending) => {
            let task_edit::PendingEdit {
                session,
                deadline,
                ack,
            } = *pending;
            let result = engine.manager.continue_task_edit(session).await;
            task_edit::step(result, ack, deadline, engine, maintenance_tx).await;
        }
        MaintenanceEvent::TaskEditDone { outcome, ack } => {
            match engine.manager.commit_task_relocation(*outcome).await {
                Ok(cleanup) => {
                    let tx = maintenance_tx.clone();
                    tokio::spawn(async move {
                        let settled = Box::new(cleanup.await);
                        if tx
                            .send(MaintenanceEvent::TaskEditSettled { settled, ack })
                            .is_err()
                        {
                            tracing::debug!("daemon closed after task edit cleanup");
                        }
                    });
                }
                Err(error) => task_edit::reply(ack, Err(task_edit::edit_error(error))),
            }
        }
        MaintenanceEvent::TaskEditSettled { settled, ack } => {
            let result = engine
                .manager
                .complete_task_edit(*settled)
                .await
                .map(|()| ActorResult::Unit)
                .map_err(task_edit::edit_error);
            task_edit::reply(ack, result);
        }
    }
}

/// 开始（或在等下载循环退出后再试）一次 BT 数据搬移；结果经维护通道回到 actor。
#[cfg(feature = "bt")]
async fn start_bt_move(
    engine: &mut Engine,
    maintenance_tx: &mpsc::UnboundedSender<MaintenanceEvent>,
    request: BtMoveRequest,
) {
    use fluxdown_engine::download_manager::BtMoveStart;

    let BtMoveRequest {
        task_id,
        save_dir,
        deadline,
        ack,
    } = request;
    let reply = |ack: oneshot::Sender<Result<ActorResult, ActorError>>,
                 result: Result<ActorResult, ActorError>| {
        if ack.send(result).is_err() {
            tracing::debug!("storage move caller disconnected before result");
        }
    };
    match engine.manager.begin_bt_move(&task_id, &save_dir).await {
        Ok(BtMoveStart::Unchanged) => reply(ack, Ok(ActorResult::Unit)),
        Ok(BtMoveStart::Wait) => {
            if tokio::time::Instant::now() >= deadline {
                engine.manager.abandon_bt_move(&task_id).await;
                reply(
                    ack,
                    Err(ActorError::TaskStateConflict(
                        "the download did not stop in time; try again".to_owned(),
                    )),
                );
                return;
            }
            let tx = maintenance_tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(BT_MOVE_RETRY_DELAY).await;
                let retry = BtMoveRequest {
                    task_id,
                    save_dir,
                    deadline,
                    ack,
                };
                if tx.send(MaintenanceEvent::BtMoveRetry(retry)).is_err() {
                    tracing::debug!("daemon actor closed while a storage move waited");
                }
            });
        }
        Ok(BtMoveStart::Started(job)) => {
            let tx = maintenance_tx.clone();
            tokio::spawn(async move {
                let outcome = job.await;
                if tx
                    .send(MaintenanceEvent::BtMoveDone { outcome, ack })
                    .is_err()
                {
                    // 搬移日志还在：下次启动时按它把新位置落库。
                    tracing::debug!("daemon actor closed before a storage move was committed");
                }
            });
        }
        Err(error) => reply(ack, Err(bt_task_op_error(error))),
    }
}

/// Kad 引导的提交：把确认存活 / 新告知 / 从网址取到的节点并入已知节点缓存（新的在前），
/// 缓存有变化时广播公开配置。订阅更新时间不动——它只表示订阅地址上次拉取成功的时刻。
#[cfg(feature = "ed2k")]
async fn commit_ed2k_kad_bootstrap(
    report: fluxdown_engine::ed2k::kad::BootstrapReport,
    engine: &mut Engine,
    events: &crate::event_hub::DaemonEventHub,
) -> Result<fluxdown_protocol::Ed2kKadBootstrapDto, ActorError> {
    let db_error =
        |error: fluxdown_engine::error::DbError| ActorError::Operation(format!("{error:#}"));
    let mut node_count = engine
        .db
        .get_config("ed2k_nodes_dat_count")
        .await
        .map_err(db_error)?
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    if !report.contacts.is_empty() {
        let cached = fluxdown_engine::ed2k::load_nodes_dat(&engine.db)
            .await
            .map_err(db_error)?;
        let (nodes_dat, merged) =
            fluxdown_engine::ed2k::kad::merge_into_cache(report.contacts, &cached);
        node_count = u32::try_from(merged).unwrap_or(u32::MAX);
        let values = BTreeMap::from([
            (
                "ed2k_nodes_dat_cache".to_owned(),
                base64::engine::general_purpose::STANDARD.encode(&nodes_dat),
            ),
            ("ed2k_nodes_dat_count".to_owned(), node_count.to_string()),
        ]);
        engine
            .db
            .set_config_batch_atomic(&values)
            .await
            .map_err(db_error)?;
        publish_subscription_config(engine, events).await;
    }
    Ok(fluxdown_protocol::Ed2kKadBootstrapDto {
        contacted: report.contacted,
        responded: report.responded,
        discovered: report.discovered,
        node_count,
        nodes: report.nodes.into_iter().map(ed2k_kad_node_to_dto).collect(),
        error: report.error,
    })
}

#[cfg(feature = "ed2k")]
fn ed2k_kad_node_to_dto(
    node: fluxdown_engine::ed2k::status::KadNodeRow,
) -> fluxdown_protocol::Ed2kKadNodeDto {
    use fluxdown_engine::ed2k::status::{KadNodeOrigin, KadNodeState};
    use fluxdown_protocol::{Ed2kKadNodeOrigin, Ed2kKadNodeState};
    fluxdown_protocol::Ed2kKadNodeDto {
        addr: node.addr,
        id: node.id,
        origin: match node.origin {
            KadNodeOrigin::Bootstrap => Ed2kKadNodeOrigin::Bootstrap,
            KadNodeOrigin::Discovered => Ed2kKadNodeOrigin::Discovered,
        },
        state: match node.state {
            KadNodeState::Known => Ed2kKadNodeState::Known,
            KadNodeState::Queried => Ed2kKadNodeState::Queried,
            KadNodeState::Responded => Ed2kKadNodeState::Responded,
        },
        tcp_port: node.tcp_port,
        version: node.version,
    }
}

#[cfg(feature = "ed2k")]
async fn commit_ed2k_nodes(
    outcome: fluxdown_engine::ed2k::kad::NodesFetchOutcome,
    engine: &mut Engine,
) -> Result<fluxdown_protocol::Ed2kNodesSubRefreshResponse, ActorError> {
    let db_error =
        |error: fluxdown_engine::error::DbError| ActorError::Operation(format!("{error:#}"));
    let config_i64 = |value: Option<String>| value.and_then(|value| value.parse::<i64>().ok());
    let mut updated_at = config_i64(
        engine
            .db
            .get_config("ed2k_nodes_dat_updated_at")
            .await
            .map_err(db_error)?,
    )
    .unwrap_or(0);
    let mut node_count = config_i64(
        engine
            .db
            .get_config("ed2k_nodes_dat_count")
            .await
            .map_err(db_error)?,
    )
    .unwrap_or(0);
    // 全部源失败时保留旧缓存：过期的引导节点仍可能有存活的。
    if outcome.is_success() {
        updated_at = now_unix_secs();
        node_count = i64::try_from(outcome.node_count).unwrap_or(i64::MAX);
        let values = BTreeMap::from([
            (
                "ed2k_nodes_dat_cache".to_owned(),
                base64::engine::general_purpose::STANDARD.encode(&outcome.nodes_dat),
            ),
            ("ed2k_nodes_dat_count".to_owned(), node_count.to_string()),
            (
                "ed2k_nodes_dat_updated_at".to_owned(),
                updated_at.to_string(),
            ),
        ]);
        engine
            .db
            .set_config_batch_atomic(&values)
            .await
            .map_err(db_error)?;
    }
    Ok(fluxdown_protocol::Ed2kNodesSubRefreshResponse {
        success: outcome.is_success(),
        node_count,
        ok_sources: i64::try_from(outcome.ok_sources).unwrap_or(i64::MAX),
        total_sources: i64::try_from(outcome.total_sources).unwrap_or(i64::MAX),
        updated_at,
        error: outcome.error,
    })
}

#[cfg(feature = "ed2k")]
fn ed2k_network_to_dto(
    view: fluxdown_engine::ed2k::status::NetworkView,
) -> fluxdown_protocol::Ed2kNetworkDto {
    use fluxdown_engine::ed2k::status::{IdKind, UpnpState};
    use fluxdown_protocol::{Ed2kIdKind, Ed2kUpnpStatus};
    fluxdown_protocol::Ed2kNetworkDto {
        id: match view.client.id {
            IdKind::None => Ed2kIdKind::None,
            IdKind::Low => Ed2kIdKind::Low,
            IdKind::High => Ed2kIdKind::High,
        },
        client_id: view.client.client_id,
        server: view.client.server,
        listen_port: view.client.listen_port,
        upnp: match view.client.upnp {
            UpnpState::Disabled => Ed2kUpnpStatus::Disabled,
            UpnpState::Pending => Ed2kUpnpStatus::Pending,
            UpnpState::Mapped => Ed2kUpnpStatus::Mapped,
            UpnpState::Failed => Ed2kUpnpStatus::Failed,
        },
        external_ip: view.client.external_ip,
        upnp_error: view.client.upnp_error,
        upnp_enabled: view.upnp_enabled,
        kad_enabled: view.kad_enabled,
        kad_nodes: view.kad_nodes,
        server_count: view.server_count,
        error: view.error,
    }
}

/// 引擎的 eD2K 任务实况 → wire DTO（引擎不依赖 protocol，转换放在 daemon 边界）。
#[cfg(feature = "ed2k")]
fn ed2k_status_to_dto(
    view: fluxdown_engine::ed2k::status::Ed2kStatusView,
) -> fluxdown_protocol::Ed2kStatusDto {
    use fluxdown_engine::ed2k::status::{
        KadPhase, PeerOrigin, PeerState, ServerOrigin, ServerState, TaskPhase,
    };
    use fluxdown_protocol::{
        Ed2kKadDto, Ed2kKadPhase, Ed2kPeerCountsDto, Ed2kPeerDto, Ed2kPeerOrigin, Ed2kPeerState,
        Ed2kServerDto, Ed2kServerSource, Ed2kServerStatus, Ed2kTaskPhase,
    };
    let task = view.task;
    fluxdown_protocol::Ed2kStatusDto {
        phase: match task.phase {
            TaskPhase::Idle => Ed2kTaskPhase::Idle,
            TaskPhase::Searching => Ed2kTaskPhase::Searching,
            TaskPhase::Downloading => Ed2kTaskPhase::Downloading,
            TaskPhase::Waiting => Ed2kTaskPhase::Waiting,
            TaskPhase::Verifying => Ed2kTaskPhase::Verifying,
        },
        next_search_at: task.next_search_at,
        file_hash: view.file_hash,
        parts_total: view.parts_total,
        parts_done: task.parts_done,
        max_sources: task.max_sources,
        segments: view.segments,
        network: ed2k_network_to_dto(view.network),
        peer_counts: Ed2kPeerCountsDto {
            total: task.peer_counts.total,
            transferring: task.peer_counts.transferring,
            connected: task.peer_counts.connected,
            queued: task.peer_counts.queued,
            connecting: task.peer_counts.connecting,
            cooldown: task.peer_counts.cooldown,
            failed: task.peer_counts.failed,
            banned: task.peer_counts.banned,
        },
        peers: task
            .peers
            .into_iter()
            .map(|peer| Ed2kPeerDto {
                addr: peer.addr,
                low_id: peer.low_id,
                origin: match peer.origin {
                    PeerOrigin::Server => Ed2kPeerOrigin::Server,
                    PeerOrigin::Kad => Ed2kPeerOrigin::Kad,
                },
                state: match peer.state {
                    PeerState::Known => Ed2kPeerState::Known,
                    PeerState::Connecting => Ed2kPeerState::Connecting,
                    PeerState::Queued => Ed2kPeerState::Queued,
                    PeerState::Transferring => Ed2kPeerState::Transferring,
                    PeerState::Connected => Ed2kPeerState::Connected,
                    PeerState::Cooldown => Ed2kPeerState::Cooldown,
                    PeerState::Failed => Ed2kPeerState::Failed,
                    PeerState::Banned => Ed2kPeerState::Banned,
                },
                queue_rank: peer.queue_rank,
                client: peer.client,
                nickname: peer.nickname,
                downloaded: peer.downloaded,
                down_bps: peer.down_bps,
                parts: peer.parts,
                part: peer.part,
                message: peer.message,
                retry_at: peer.retry_at,
            })
            .collect(),
        servers: task
            .servers
            .into_iter()
            .map(|server| Ed2kServerDto {
                addr: server.addr,
                source: match server.origin {
                    ServerOrigin::Manual => Ed2kServerSource::Manual,
                    ServerOrigin::Subscription => Ed2kServerSource::Subscription,
                },
                status: match server.state {
                    ServerState::Querying => Ed2kServerStatus::Querying,
                    ServerState::Working => Ed2kServerStatus::Working,
                    ServerState::NotWorking => Ed2kServerStatus::NotWorking,
                },
                connected: server.connected,
                sources: server.sources,
                message: server.message,
                last_query_at: server.last_query_at,
            })
            .collect(),
        kad: Ed2kKadDto {
            phase: match task.kad.phase {
                KadPhase::Idle => Ed2kKadPhase::Idle,
                KadPhase::Bootstrapping => Ed2kKadPhase::Bootstrapping,
                KadPhase::FindingNodes => Ed2kKadPhase::FindingNodes,
                KadPhase::Searching => Ed2kKadPhase::Searching,
                KadPhase::Done => Ed2kKadPhase::Done,
            },
            bootstrap_nodes: task.kad.bootstrap_nodes,
            responded: task.kad.responded,
            discovered: task.kad.discovered,
            sources: task.kad.sources,
            last_search_at: task.kad.last_search_at,
            nodes: task
                .kad
                .nodes
                .into_iter()
                .map(ed2k_kad_node_to_dto)
                .collect(),
        },
    }
}

fn file_hash_error(error: fluxdown_engine::file_hash::FileHashError) -> ActorError {
    use fluxdown_engine::file_hash::FileHashError;
    match error {
        FileHashError::NotFound => ActorError::NotFound,
        FileHashError::NotEligible | FileHashError::InvalidExpectedHash(_) => {
            ActorError::InvalidArgument(error.to_string())
        }
        FileHashError::Busy => ActorError::Conflict(error.to_string()),
        // 取消只来自删除 / 重新下载 / 关停：对调用方即「任务已变化」，不是计算失败。
        FileHashError::Stale | FileHashError::Cancelled => {
            ActorError::TaskStateConflict(error.to_string())
        }
        FileHashError::Failed(_) => ActorError::Operation(error.to_string()),
    }
}

fn measure_error(error: fluxdown_engine::download_manager::net_probe::MeasureError) -> ActorError {
    use fluxdown_engine::download_manager::net_probe::MeasureError;
    match error {
        MeasureError::NotFound => ActorError::NotFound,
        MeasureError::InvalidArgument(message) => ActorError::InvalidArgument(message),
        MeasureError::Busy => ActorError::Conflict(error.to_string()),
        MeasureError::Failed(message) => ActorError::Operation(message),
    }
}

#[cfg(feature = "bt")]
async fn commit_tracker_refresh(
    outcome: fluxdown_engine::tracker_subscription::FetchOutcome,
    engine: &mut Engine,
) -> Result<fluxdown_protocol::TrackerSubRefreshResponse, ActorError> {
    let mut updated_at = engine
        .db
        .get_config("bt_tracker_sub_updated_at")
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    if outcome.is_success() {
        updated_at = now_unix_secs();
        // 新列表只经 `set_bt_config` 热生效于此后加入的种子（对齐 qBittorrent
        // 「自动添加到新下载」），不重建 BT 会话、不打断做种与下载。
        let values = BTreeMap::from([
            (
                "bt_tracker_sub_cache".to_owned(),
                outcome.trackers.join("\n"),
            ),
            (
                "bt_tracker_sub_updated_at".to_owned(),
                updated_at.to_string(),
            ),
        ]);
        engine
            .db
            .set_config_batch_atomic(&values)
            .await
            .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
        let all = engine
            .db
            .get_all_config()
            .await
            .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
        engine
            .manager
            .set_bt_config(crate::config::bt_config_from_map(&all));
    }
    Ok(fluxdown_protocol::TrackerSubRefreshResponse {
        success: outcome.is_success(),
        tracker_count: outcome.trackers.len() as i64,
        ok_sources: outcome.ok_sources as i64,
        total_sources: outcome.total_sources as i64,
        updated_at,
        error: outcome.error,
    })
}

#[cfg(feature = "ed2k")]
async fn commit_ed2k_refresh(
    outcome: fluxdown_engine::ed2k::server_subscription::ServerFetchOutcome,
    engine: &mut Engine,
) -> Result<fluxdown_protocol::Ed2kServerSubRefreshResponse, ActorError> {
    let mut updated_at = engine
        .db
        .get_config("ed2k_server_sub_updated_at")
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    if outcome.is_success() {
        updated_at = now_unix_secs();
        let values = BTreeMap::from([
            (
                "ed2k_server_sub_cache".to_owned(),
                outcome.servers.join(","),
            ),
            (
                "ed2k_server_sub_updated_at".to_owned(),
                updated_at.to_string(),
            ),
            (
                "ed2k_server_sub_cache_version".to_owned(),
                fluxdown_engine::ed2k::server_subscription::CACHE_FORMAT_VERSION.to_string(),
            ),
        ]);
        engine
            .db
            .set_config_batch_atomic(&values)
            .await
            .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    }
    Ok(fluxdown_protocol::Ed2kServerSubRefreshResponse {
        success: outcome.is_success(),
        server_count: outcome.servers.len() as i64,
        ok_sources: outcome.ok_sources as i64,
        total_sources: outcome.total_sources as i64,
        updated_at,
        error: outcome.error,
    })
}

/// 引擎 BT 实况 → wire DTO（引擎不依赖 protocol，转换放在 daemon 边界）。
#[cfg(feature = "bt")]
fn bt_status_to_dto(
    view: fluxdown_engine::bt_status::BtStatusView,
) -> fluxdown_protocol::BtStatusDto {
    use fluxdown_engine::bt_status::{DhtStatus, TrackerSource, TrackerState, WebSeedState};
    use fluxdown_protocol::{BtDhtDto, BtDhtState, BtTrackerDto, BtTrackerSource, BtTrackerStatus};
    let state = |state: BtDhtState| BtDhtDto {
        state,
        ..BtDhtDto::default()
    };
    let dht = match view.dht {
        DhtStatus::Disabled => state(BtDhtState::Disabled),
        DhtStatus::Private => state(BtDhtState::Private),
        DhtStatus::Idle => state(BtDhtState::Idle),
        DhtStatus::Unavailable => state(BtDhtState::Unavailable),
        DhtStatus::Running(nodes) => BtDhtDto {
            state: BtDhtState::Running,
            nodes_v4: nodes.ipv4,
            nodes_v6: nodes.ipv6,
        },
    };
    fluxdown_protocol::BtStatusDto {
        dht_enabled: view.dht_enabled,
        dht: Some(dht),
        peer_counts: fluxdown_protocol::BtPeerCountsDto {
            live: view.counts.live,
            connecting: view.counts.connecting,
            queued: view.counts.queued,
            seen: view.counts.seen,
            dead: view.counts.dead,
        },
        trackers: view
            .trackers
            .into_iter()
            .map(|row| BtTrackerDto {
                url: row.url,
                source: match row.source {
                    TrackerSource::Torrent => BtTrackerSource::Torrent,
                    TrackerSource::Session => BtTrackerSource::Session,
                },
                status: match row.state {
                    TrackerState::NotContacted => BtTrackerStatus::NotContacted,
                    TrackerState::Updating => BtTrackerStatus::Updating,
                    TrackerState::Working => BtTrackerStatus::Working,
                    TrackerState::NotWorking => BtTrackerStatus::NotWorking,
                },
                peers: row.peers,
                message: row.message,
                detail: row.detail,
                last_ok_at: row.last_ok_at,
                next_announce_at: row.next_announce_at,
                tier: row.tier,
                seeders: row.seeders,
                leechers: row.leechers,
                downloaded: row.downloaded,
            })
            .collect(),
        peers: view.peers.into_iter().map(peer_row_to_dto).collect(),
        web_seeds: view
            .web_seeds
            .into_iter()
            .map(|seed| fluxdown_protocol::BtWebSeedDto {
                url: seed.url,
                state: match seed.state {
                    WebSeedState::Idle => "idle",
                    WebSeedState::Downloading => "downloading",
                    WebSeedState::BackingOff => "backingOff",
                    WebSeedState::Disabled => "disabled",
                    WebSeedState::Pending => "pending",
                    WebSeedState::Rejected => "rejected",
                }
                .to_owned(),
                downloaded: seed.downloaded,
                message: seed.message,
            })
            .collect(),
        info_hash: view.info_hash,
        info_hash_v2: view.info_hash_v2,
    }
}

/// 引擎端口映射实况 → wire DTO。
#[cfg(feature = "bt")]
fn bt_port_status_to_dto(
    view: fluxdown_engine::bt_status::BtPortStatusView,
) -> fluxdown_protocol::BtPortStatusDto {
    use fluxdown_engine::bt_status::{PortMappingMethod, PortMappingState};
    fluxdown_protocol::BtPortStatusDto {
        running: view.running,
        listen_port: u32::from(view.listen_port),
        mappings: view
            .mappings
            .into_iter()
            .map(|row| {
                let (state, message) = match row.state {
                    PortMappingState::Pending => ("pending", String::new()),
                    PortMappingState::Mapped => ("mapped", String::new()),
                    PortMappingState::Failed(reason) => ("failed", reason),
                };
                fluxdown_protocol::BtPortMappingDto {
                    protocol: if row.udp { "udp" } else { "tcp" }.to_owned(),
                    internal_port: u32::from(row.internal_port),
                    external_port: row.external_port.map_or(0, u32::from),
                    method: match row.method {
                        Some(PortMappingMethod::Upnp) => "upnp",
                        Some(PortMappingMethod::NatPmp) => "natPmp",
                        Some(PortMappingMethod::Pcp) => "pcp",
                        None => "",
                    }
                    .to_owned(),
                    external_ip: row.external_ip.map(|ip| ip.to_string()).unwrap_or_default(),
                    state: state.to_owned(),
                    message,
                }
            })
            .collect(),
    }
}

/// 引擎 BT 任务级操作错误 → actor 领域错误。
#[cfg(feature = "bt")]
fn bt_task_op_error(error: fluxdown_engine::bt_task_files::BtTaskOpError) -> ActorError {
    use fluxdown_engine::bt_task_files::BtTaskOpError;
    match error {
        BtTaskOpError::NotFound => ActorError::NotFound,
        BtTaskOpError::InvalidArgument(message) => ActorError::InvalidArgument(message),
        BtTaskOpError::StateConflict(message) => ActorError::TaskStateConflict(message),
        BtTaskOpError::Operation(message) => ActorError::Operation(message),
        BtTaskOpError::Conflict(message) => ActorError::Conflict(message),
    }
}

/// 一个 peer 行 → wire DTO；防吸血研判（若该连接已被观察到）一并带出。
#[cfg(feature = "bt")]
fn peer_row_to_dto(peer: fluxdown_engine::bt_status::PeerRow) -> fluxdown_protocol::BtPeerDto {
    let mut dto = fluxdown_protocol::BtPeerDto {
        addr: peer.addr,
        client: peer.client,
        transport: peer.transport,
        downloaded: peer.downloaded,
        uploaded: peer.uploaded,
        down_bps: peer.down_bps,
        up_bps: peer.up_bps,
        country: peer.country,
        ..fluxdown_protocol::BtPeerDto::default()
    };
    if let Some(insight) = peer.insight {
        dto.ip_group = insight.ip_group;
        dto.group_delivered_bytes = insight.group_delivered_bytes;
        dto.suspicion = Some(insight.suspicion.to_owned());
        dto.rules = insight
            .rules
            .iter()
            .map(|rule| (*rule).to_owned())
            .collect();
        dto.action = insight.action.to_owned();
        dto.observe_only = insight.observe_only;
    }
    dto
}

#[cfg(feature = "bt")]
fn task_verify_to_dto(
    report: fluxdown_engine::bt_verify::BtIntegrityReport,
) -> fluxdown_protocol::TaskVerifyResult {
    use fluxdown_engine::bt_verify::BtIntegrityStatus;
    fluxdown_protocol::TaskVerifyResult {
        status: match report.status {
            BtIntegrityStatus::Intact => fluxdown_protocol::TaskVerifyStatus::Intact,
            BtIntegrityStatus::Damaged => fluxdown_protocol::TaskVerifyStatus::Damaged,
            BtIntegrityStatus::Unverifiable => fluxdown_protocol::TaskVerifyStatus::Unverifiable,
        },
        total_pieces: report.total_pieces,
        verified_pieces: report.verified_pieces,
        bad_pieces: report.bad_pieces,
        skipped_pieces: report.skipped_pieces,
        damaged_files: report.damaged_files,
    }
}

#[cfg(feature = "bt")]
fn integrity_error(error: fluxdown_engine::bt_verify::BtIntegrityError) -> ActorError {
    use fluxdown_engine::bt_verify::BtIntegrityError;
    match error {
        BtIntegrityError::NotFound => ActorError::NotFound,
        BtIntegrityError::NotEligible => ActorError::InvalidArgument(error.to_string()),
        BtIntegrityError::Busy => ActorError::Conflict(error.to_string()),
        BtIntegrityError::Cancelled | BtIntegrityError::Internal(_) => {
            ActorError::Operation(error.to_string())
        }
    }
}

/// 引擎探测结果 → wire DTO（引擎不依赖 protocol，转换放在 daemon 边界）。
fn link_probe_to_dto(
    probe: fluxdown_engine::meta_prober::LinkProbe,
) -> fluxdown_protocol::LinkProbeResult {
    use fluxdown_engine::meta_prober::LinkVerdict;
    use fluxdown_protocol::LinkProbeVerdict;
    fluxdown_protocol::LinkProbeResult {
        verdict: match probe.verdict {
            LinkVerdict::Resource => LinkProbeVerdict::Resource,
            LinkVerdict::NotResource => LinkProbeVerdict::NotResource,
            LinkVerdict::Unknown => LinkProbeVerdict::Unknown,
        },
        final_url: probe.final_url,
        file_name: probe.file_name,
        mime: probe.mime,
        total_bytes: probe.total_bytes,
        http_status: Some(probe.http_status),
    }
}

#[cfg(any(feature = "bt", feature = "ed2k"))]
fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs().min(i64::MAX as u64) as i64)
}

async fn cdn_reports_peek(engine: &mut Engine) -> Result<ActorResult, ActorError> {
    // CDN 加速网络关闭：不出租约（关闭时已清空待上传数据）。
    if !fluxdown_engine::cdn::crowd_enabled() {
        return Ok(ActorResult::CdnLease(None));
    }
    if let Some(raw) = engine
        .db
        .peek_cdn_report_lease()
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
    {
        let lease = serde_json::from_str::<fluxdown_protocol::CdnReportLeaseDto>(&raw)
            .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
        return Ok(ActorResult::CdnLease(Some(lease)));
    }
    let samples = fluxdown_engine::cdn::telemetry::take_all();
    if samples.is_empty() {
        return Ok(ActorResult::CdnLease(None));
    }
    let sample_values = samples
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| ActorError::Operation(error.to_string()))?;
    let lease = fluxdown_protocol::CdnReportLeaseDto {
        batch_id: uuid::Uuid::new_v4().to_string(),
        samples: sample_values,
    };
    let lease_json =
        serde_json::to_string(&lease).map_err(|error| ActorError::Operation(error.to_string()))?;
    let stored = match engine.db.lease_cdn_reports(&lease_json).await {
        Ok(stored) => stored,
        Err(error) => {
            fluxdown_engine::cdn::telemetry::restore_front(samples);
            return Err(ActorError::Operation(format!("{error:#}")));
        }
    };
    let stored_lease = serde_json::from_str::<fluxdown_protocol::CdnReportLeaseDto>(&stored)
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    if stored_lease.batch_id != lease.batch_id {
        fluxdown_engine::cdn::telemetry::restore_front(samples);
    }
    Ok(ActorResult::CdnLease(Some(stored_lease)))
}

async fn apply_cdn_config(
    engine: &mut Engine,
    values: BTreeMap<String, String>,
) -> Result<(), ActorError> {
    const ALLOWED: [&str; 3] = [
        "cdn_resolver_endpoints",
        "cdn_ecs_subnets",
        "cdn_hints_base",
    ];
    if let Some(key) = values.keys().find(|key| !ALLOWED.contains(&key.as_str())) {
        return Err(ActorError::InvalidArgument(format!(
            "unsupported CDN config key: {key}"
        )));
    }
    // 只写与当前值不同的键：未变化时不产生任何 DB 写（避免空闲周期 fsync 唤醒硬盘）。
    let current = engine
        .db
        .get_all_config()
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    let changed: BTreeMap<String, String> = values
        .into_iter()
        .filter(|(key, value)| current.get(key) != Some(value))
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    let values = changed;
    engine
        .db
        .set_config_batch_atomic(&values)
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    if let Some(value) = values.get("cdn_resolver_endpoints") {
        engine.manager.set_cdn_resolver_endpoints(value);
    }
    if let Some(value) = values.get("cdn_ecs_subnets") {
        engine.manager.set_cdn_ecs_subnets(value);
    }
    if let Some(value) = values.get("cdn_hints_base") {
        engine.manager.set_cdn_hints_base(value);
    }
    Ok(())
}

async fn patch_config(
    engine: &mut Engine,
    events: &crate::event_hub::DaemonEventHub,
    expected_revision: u64,
    mut values: BTreeMap<String, String>,
) -> Result<fluxdown_protocol::DaemonConfigSnapshot, ActorError> {
    use fluxdown_engine::bt_file_rule::{KEY, Policy};
    let mut merged = engine
        .db
        .get_all_config()
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    if let Some(raw) = values.get_mut(KEY) {
        // An older client must not overwrite a policy this daemon cannot read,
        // including through a reset to the empty, unconfigured value.
        if let Some(previous) = merged.get(KEY) {
            Policy::parse(previous).map_err(ActorError::InvalidArgument)?;
        }
        if !raw.is_empty() {
            let policy = Policy::parse(raw).map_err(ActorError::InvalidArgument)?;
            *raw = serde_json::to_string(&policy)
                .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
        }
    }
    merged.extend(
        values
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    if let Some(raw) = values.get(fluxdown_engine::proxy_config::rules::PROXY_RULES_KEY)
        && let Some(first) = fluxdown_engine::proxy_config::rules::validate(raw).first()
    {
        return Err(ActorError::InvalidArgument(first.message()));
    }
    let site_request_headers = values
        .get(fluxdown_engine::site_request_headers::KEY)
        .map(|raw| fluxdown_engine::site_request_headers::SiteRequestHeaders::parse(raw))
        .transpose()
        .map_err(ActorError::InvalidArgument)?;
    let site_user_agent_rules = values
        .get(fluxdown_engine::site_user_agent::CONFIG_KEY)
        .map(|raw| fluxdown_engine::site_user_agent::Rules::parse_update(raw))
        .transpose()
        .map_err(ActorError::InvalidArgument)?;
    for (key, value) in &values {
        if fluxdown_engine::protocol_proxy::is_key(key) {
            fluxdown_engine::protocol_proxy::validate(key, value)
                .map_err(|error| ActorError::InvalidArgument(format!("{key}: {error}")))?;
        }
    }
    if values.keys().any(|key| {
        (key.starts_with("proxy_") && !fluxdown_engine::protocol_proxy::is_key(key))
            || key == "global_user_agent"
    }) {
        // 与引擎实际应用时一致地构建 client：非法代理或 UA（HeaderValue 规则）
        // 必须在提交前被拒绝，否则毒值落库后会导致下次启动失败。
        let proxy = fluxdown_engine::proxy_config::ProxyConfig::from_config_map(&merged);
        let user_agent = merged
            .get("global_user_agent")
            .map(String::as_str)
            .unwrap_or_default();
        fluxdown_engine::http_client::build_client(&proxy, user_agent)
            .map_err(|error| ActorError::InvalidArgument(format!("{error:#}")))?;
    }
    let revision = engine
        .db
        .apply_config_patch_atomic(expected_revision, &values)
        .await
        .map_err(|error| match error {
            fluxdown_engine::db::ConfigPatchError::RevisionConflict { current, .. } => {
                ActorError::RevisionConflict { current }
            }
            other => ActorError::Operation(format!("{other:#}")),
        })?;
    if let Some(rules) = site_request_headers {
        engine.manager.set_site_request_headers(rules);
    }
    if let Some(rules) = site_user_agent_rules {
        engine.manager.set_site_user_agent_rules(rules);
    }
    // DB 与 revision 已提交：即便在线应用失败，也必须广播已提交快照，
    // 否则事件快照与 DB revision 分叉，后续 patch 会一直冲突。
    let applied = apply_live_config(engine, &merged, values.keys()).await;
    let snapshot = fluxdown_protocol::DaemonConfigSnapshot {
        revision,
        values: crate::config::public_config_values(&merged),
    };
    events.publish(fluxdown_protocol::DaemonEvent::ConfigChanged(
        snapshot.clone(),
    ));
    applied?;
    Ok(snapshot)
}

/// 清空引擎学习的域名连接策略（内存 + 持久化），并以刷新后的公开配置广播
/// `ConfigChanged`（该只读键随快照可见）。用户配置 revision 不变。
async fn clear_conn_policy(
    engine: &mut Engine,
    events: &crate::event_hub::DaemonEventHub,
) -> Result<fluxdown_protocol::ConnPolicySummaryDto, ActorError> {
    engine.manager.clear_domain_conn_caps();
    engine
        .db
        .set_config(DOMAIN_CONN_CAPS_KEY, "")
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    let mut all = engine
        .db
        .get_all_config()
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    // 引擎的落盘是 fire-and-forget，快照以刚写入的空值为准。
    all.insert(DOMAIN_CONN_CAPS_KEY.to_owned(), String::new());
    publish_public_config(&all, events);
    Ok(fluxdown_protocol::ConnPolicySummaryDto { domain_count: 0 })
}

/// 引擎持久化域名连接策略的 config 键（引擎侧 `segment_coordinator` 私有常量）。
const DOMAIN_CONN_CAPS_KEY: &str = "domain_conn_caps";

/// 删除单个站点凭据；站点不存在返回 [`ActorError::NotFound`]。
async fn delete_site_auth(
    db: &fluxdown_engine::db::Db,
    site: &str,
) -> Result<Vec<fluxdown_protocol::SiteAuthEntryDto>, ActorError> {
    let json = db
        .get_config(fluxdown_engine::site_auth::SITE_AUTH_CONFIG_KEY)
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .unwrap_or_default();
    let mut store = fluxdown_engine::site_auth::parse_store(&json);
    if store.remove(site).is_none() {
        return Err(ActorError::NotFound);
    }
    save_site_auth(db, &store).await
}

/// 写回站点凭据表（与引擎 `apply_site_auth` 同一 `set_config` 路径：该键
/// 不属用户配置目录，不触碰 revision），返回脱敏后的列表。
async fn save_site_auth(
    db: &fluxdown_engine::db::Db,
    store: &BTreeMap<String, fluxdown_engine::site_auth::SiteCredential>,
) -> Result<Vec<fluxdown_protocol::SiteAuthEntryDto>, ActorError> {
    db.set_config(
        fluxdown_engine::site_auth::SITE_AUTH_CONFIG_KEY,
        &fluxdown_engine::site_auth::serialize_store(store),
    )
    .await
    .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    Ok(site_auth_entries(store))
}

/// 站点凭据表的脱敏投影（只含站点键与用户名，密码永不出 daemon）。
pub fn site_auth_entries(
    store: &BTreeMap<String, fluxdown_engine::site_auth::SiteCredential>,
) -> Vec<fluxdown_protocol::SiteAuthEntryDto> {
    store
        .iter()
        .map(|(site, credential)| fluxdown_protocol::SiteAuthEntryDto {
            site: site.clone(),
            user: credential.user.clone(),
        })
        .collect()
}

/// 站点键归一化：完整 URL 直接取 `site_key`，裸 `host` / `host:port` 补 `https://` 再取；
/// 非 http(s) 或无法解析返回 `None`（旧 headless 宿主 `normalize_site` 的收紧版：带 scheme 的
/// 输入不再套 `https://` 二次解析，避免 `ftp://host` 被误当成站点 `ftp`）。
pub fn normalize_site(input: &str) -> Option<String> {
    let input = input.trim();
    let direct = fluxdown_engine::site_auth::site_key(input);
    if input.contains("://") {
        return direct;
    }
    direct.or_else(|| fluxdown_engine::site_auth::site_key(&format!("https://{input}")))
}

/// 新增或覆盖单站点凭据；`site` 必须已归一化，`user` 必须已去空白且非空。
async fn upsert_site_auth(
    db: &fluxdown_engine::db::Db,
    site: String,
    user: String,
    pass: String,
) -> Result<fluxdown_protocol::SiteAuthEntryDto, ActorError> {
    let json = db
        .get_config(fluxdown_engine::site_auth::SITE_AUTH_CONFIG_KEY)
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .unwrap_or_default();
    let mut store = fluxdown_engine::site_auth::parse_store(&json);
    store.insert(
        site.clone(),
        fluxdown_engine::site_auth::SiteCredential {
            user: user.clone(),
            pass,
        },
    );
    save_site_auth(db, &store).await?;
    Ok(fluxdown_protocol::SiteAuthEntryDto { site, user })
}

/// 请求未指定队列时套用设置项 `default_queue_id`；默认队列为空或已被删除时保持空串，由引擎归入
/// 内置主队列。
async fn resolve_queue_id(
    db: &fluxdown_engine::db::Db,
    requested: String,
) -> Result<String, ActorError> {
    if !requested.is_empty() {
        return Ok(requested);
    }
    let Some(preferred) = db
        .get_config("default_queue_id")
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .filter(|value| !value.is_empty())
    else {
        return Ok(requested);
    };
    if fluxdown_engine::model::is_builtin_queue(&preferred) {
        return Ok(preferred);
    }
    let exists = db
        .load_all_queues()
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .iter()
        .any(|queue| queue.queue_id == preferred);
    Ok(if exists { preferred } else { requested })
}

/// 请求未指定保存目录时依次套用设置项 `default_save_dir` 与系统下载目录。
pub(crate) async fn resolve_save_dir(
    db: &fluxdown_engine::db::Db,
    requested: String,
) -> Result<String, ActorError> {
    if !requested.trim().is_empty() {
        #[cfg(target_os = "ios")]
        let requested = db
            .current_documents_dir(requested)
            .await
            .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
        return Ok(requested);
    }
    let configured = db
        .get_config("default_save_dir")
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .unwrap_or_default();
    if configured.trim().is_empty() {
        Ok(fluxdown_engine::user_dirs::download_dir_or_cwd())
    } else {
        Ok(configured)
    }
}

/// 引擎单项建任务结果 → wire 结果。逐项拒绝都是参数问题（`InvalidArgument`），
/// `field` 指向出问题的条目字段；`RpcErrorData` 不带文案，细节只进日志。
fn create_task_outcome(outcome: BatchItemOutcome) -> CreateTaskOutcome {
    match outcome {
        BatchItemOutcome::Created(task_id) | BatchItemOutcome::Existing(task_id) => {
            CreateTaskOutcome {
                task_id: Some(task_id),
                error: None,
            }
        }
        BatchItemOutcome::Rejected(rejection) => {
            let field = match rejection {
                CreateRejection::BtDisabled
                | CreateRejection::UnsupportedProtocol
                | CreateRejection::InvalidThunderLink(_) => "url",
                CreateRejection::InvalidChecksum(_) => "checksum",
                CreateRejection::InvalidHeaders(_) => "headers",
                CreateRejection::InvalidBtRule => "bt_file_rule_policy",
            };
            CreateTaskOutcome {
                task_id: None,
                error: Some(RpcErrorData {
                    field: Some(field.to_owned()),
                    ..RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
                }),
            }
        }
    }
}

async fn apply_live_config<'a>(
    engine: &mut Engine,
    all: &HashMap<String, String>,
    keys: impl Iterator<Item = &'a String>,
) -> Result<(), ActorError> {
    let keys = keys.map(String::as_str).collect::<Vec<_>>();
    if keys.contains(&"max_concurrent_tasks")
        && let Some(value) = all
            .get("max_concurrent_tasks")
            .and_then(|value| value.parse::<usize>().ok())
    {
        engine.manager.set_max_concurrent(value).await;
    }
    if keys.contains(&"speed_limit_bytes")
        && let Some(value) = all
            .get("speed_limit_bytes")
            .and_then(|value| value.parse::<u64>().ok())
    {
        engine.manager.set_speed_limit(value);
    }
    if keys.contains(&"upload_limit_bytes")
        && let Some(value) = all
            .get("upload_limit_bytes")
            .and_then(|value| value.parse::<u64>().ok())
    {
        engine.manager.set_upload_speed_limit(value);
    }
    if keys.contains(&"default_save_dir")
        && let Some(value) = all.get("default_save_dir")
    {
        engine.manager.set_default_save_dir(value.clone());
    }
    if keys.contains(&"default_segments")
        && let Some(value) = all
            .get("default_segments")
            .and_then(|value| value.parse::<i32>().ok())
    {
        engine.manager.set_default_segments(value);
    }
    if keys.contains(&"auto_max_connections")
        && let Some(value) = all
            .get("auto_max_connections")
            .and_then(|value| value.parse::<i32>().ok())
    {
        engine.manager.set_auto_max_connections(value);
    }
    if keys.contains(&"cdn_crowd_enabled") {
        engine.manager.set_cdn_crowd_enabled(
            all.get("cdn_crowd_enabled")
                .is_none_or(|value| matches!(value.as_str(), "true" | "1")),
        );
    }
    if keys.contains(&"cdn_multi_enabled") {
        engine.manager.set_cdn_multi_enabled(
            all.get("cdn_multi_enabled")
                .is_some_and(|value| value == "true"),
        );
    }
    if keys.contains(&"cdn_max_nodes")
        && let Some(value) = all
            .get("cdn_max_nodes")
            .and_then(|value| value.parse::<i32>().ok())
    {
        engine.manager.set_cdn_max_nodes(value);
    }
    if keys.contains(&"multi_nic_enabled") {
        engine.manager.set_multi_nic_enabled(
            all.get("multi_nic_enabled")
                .is_some_and(|value| value == "true"),
        );
    }
    if keys.contains(&"max_auto_retries")
        && let Some(value) = all
            .get("max_auto_retries")
            .and_then(|value| value.parse::<i32>().ok())
    {
        engine.manager.set_max_auto_retries(value);
    }
    if keys.contains(&"auto_retry_delay_secs")
        && let Some(value) = all
            .get("auto_retry_delay_secs")
            .and_then(|value| value.parse::<u64>().ok())
    {
        engine.manager.set_auto_retry_delay_secs(value);
    }
    if keys.contains(&"use_server_time") {
        engine.manager.set_use_server_time(
            all.get("use_server_time")
                .is_some_and(|value| value == "true"),
        );
    }
    if keys.contains(&"file_exists_behavior") {
        engine.manager.set_file_exists_behavior(
            all.get("file_exists_behavior")
                .map(|value| FileExistsBehavior::from_config_str(value))
                .unwrap_or(FileExistsBehavior::Rename),
        );
    }
    if keys.contains(&"file_missing_action") {
        engine.manager.set_missing_file_auto_delete(
            all.get("file_missing_action")
                .is_some_and(|value| value == "delete"),
        );
    }
    if keys.contains(&"idle_file_scan") {
        engine.manager.set_idle_file_scan(
            all.get("idle_file_scan")
                .is_some_and(|value| value == "true" || value == "1"),
        );
    }
    if keys.contains(&"hash_after_download") || keys.contains(&"hash_algorithm") {
        engine
            .manager
            .set_hash_after_download(crate::runtime::hash_after_download(all));
    }
    if keys.contains(&"completed_record_retention_days") {
        engine.manager.set_completed_record_retention_days(
            crate::runtime::completed_record_retention_days(
                all.get("completed_record_retention_days")
                    .map(String::as_str),
            ),
        );
        // 设置变更立即生效（跳过去抖）；清理只删记录，失败只记日志。
        engine.manager.purge_expired_completed_records(true).await;
    }
    if keys.contains(&"global_user_agent")
        && let Some(value) = all.get("global_user_agent")
    {
        engine
            .manager
            .set_user_agent(value.clone())
            .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    }
    let rules_key = fluxdown_engine::proxy_config::rules::PROXY_RULES_KEY;
    let bt_proxy_changed = keys
        .iter()
        .any(|key| fluxdown_engine::protocol_proxy::is_key(key))
        && engine.manager.set_protocol_proxies(all);
    if keys.iter().any(|key| {
        key.starts_with("proxy_")
            && *key != rules_key
            && !fluxdown_engine::protocol_proxy::is_key(key)
    }) {
        engine
            .manager
            .set_proxy_config(fluxdown_engine::proxy_config::ProxyConfig::from_config_map(
                all,
            ))
            .await
            .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    } else if keys.contains(&rules_key) {
        engine.manager.set_proxy_rules(
            fluxdown_engine::proxy_config::ProxyConfig::from_config_map(all).rules,
        );
    }
    let bt_session_rebuild =
        bt_proxy_changed || crate::config::bt_session_rebuild_needed(&keys, all);
    if bt_session_rebuild || keys.iter().any(|key| key.starts_with("bt_")) {
        engine
            .manager
            .set_bt_config(crate::config::bt_config_from_map(all));
        // 只有会话级设置需要重建会话；tracker 列表（自定义 / 订阅开关与地址）与连接数上限
        // 已由上面的 `set_bt_config` 热生效。
        if bt_session_rebuild {
            engine.manager.invalidate_bt_session().await;
        }
    }
    // eD2K 设置热生效：UPnP 开关立即建立 / 撤销映射；服务器列表、Kad 开关与引导节点
    // 订阅由各任务在下一轮找源前重读。监听端口只在监听器首次绑定时读取。
    #[cfg(feature = "ed2k")]
    if keys.iter().any(|key| key.starts_with("ed2k_"))
        || keys.contains(&fluxdown_engine::protocol_proxy::ED2K_KEY)
    {
        fluxdown_engine::ed2k::apply_live_settings(&engine.db)
            .await
            .map_err(|error| ActorError::Operation(format!("{error:#}")))?;
    }
    // 防吸血配置全部热生效：不在监听类键之列，不重建 BT 会话。
    #[cfg(feature = "bt")]
    if keys.iter().any(|key| key.starts_with("bt_guard_")) {
        engine
            .manager
            .set_bt_guard_config(crate::config::bt_guard_config_from_map(all));
    }
    if keys.contains(&"webhook.endpoints")
        && let Some(value) = all.get("webhook.endpoints")
    {
        engine.manager.set_webhook_endpoints(value);
    }
    if keys.contains(&"log_max_size_mb") {
        apply_log_limit(all);
    }
    Ok(())
}

fn decode_torrent_b64(value: Option<&str>) -> Result<Vec<u8>, ActorError> {
    match value {
        Some(encoded) if !encoded.is_empty() => base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|error| ActorError::InvalidArgument(format!("invalid torrentB64: {error}"))),
        _ => Ok(Vec::new()),
    }
}

/// 把持久化的日志大小上限（MB，缺省 / 非法 = 目录默认值）应用到引擎 logger。
fn apply_log_limit(config: &HashMap<String, String>) {
    fluxdown_engine::logger::set_max_total_bytes(log_limit_bytes(config));
}

fn log_limit_bytes(config: &HashMap<String, String>) -> u64 {
    const KEY: &str = "log_max_size_mb";
    let default_mb = fluxdown_protocol::daemon_config_default(KEY)
        .parse::<u64>()
        .unwrap_or(10);
    let mb = config
        .get(KEY)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|mb| (1..=1024).contains(mb))
        .unwrap_or(default_mb);
    mb * 1024 * 1024
}

/// 把引擎持久化的投递历史并入 daemon 投影（合并语义，不覆盖启动后已到达的增量）。
fn publish_webhook_history(engine: &Engine, events: &crate::event_hub::DaemonEventHub) {
    let history: Vec<_> = engine
        .webhook_deliveries()
        .into_iter()
        .map(fluxdown_engine_protocol::webhook_delivery_to_dto)
        .collect();
    if !history.is_empty() {
        events.publish(fluxdown_protocol::DaemonEvent::WebhooksChanged(history));
    }
}

/// 批量删除结果 → 操作结果：预读 / 提交失败，或有任务因文件清理失败而保留（其余已删除）
/// 时报错，调用方据此向用户提示。
fn batch_delete_result(
    result: Result<
        fluxdown_engine::download_manager::BatchDeleteOutcome,
        fluxdown_engine::error::DbError,
    >,
) -> Result<usize, ActorError> {
    match result {
        Ok(outcome) if outcome.shared_outputs_failed > 0 => Err(ActorError::Operation(format!(
            "{} task record(s) deleted, {} task(s) kept, and {} shared output(s) could not be removed",
            outcome.deleted, outcome.failed, outcome.shared_outputs_failed
        ))),
        Ok(outcome) if outcome.failed == 0 => Ok(outcome.deleted),
        Ok(outcome) => Err(ActorError::TaskFilesKept {
            in_use: outcome.files_in_use,
            message: format!(
                "{} task(s) kept because their files could not be removed ({} deleted)",
                outcome.failed, outcome.deleted
            ),
        }),
        Err(error) => Err(ActorError::Operation(format!("{error:#}"))),
    }
}

/// 单任务删除被拒 → 操作结果：文件清理失败回报「任务已保留」及是否被占用，其余为操作失败。
fn delete_task_error(error: fluxdown_engine::download_manager::DeleteTaskError) -> ActorError {
    use fluxdown_engine::download_manager::DeleteTaskError;
    match &error {
        DeleteTaskError::Cleanup(_) => ActorError::TaskFilesKept {
            in_use: error.is_file_in_use(),
            message: format!("task kept: {error}"),
        },
        DeleteTaskError::Record(_) => ActorError::Operation(error.to_string()),
    }
}

fn restart_file_error(error: fluxdown_engine::error::DownloadError) -> ActorError {
    match error {
        fluxdown_engine::error::DownloadError::BrowserRequestRequired => {
            ActorError::BrowserRequestRequired
        }
        _ => ActorError::Operation(format!("{error:#}")),
    }
}

/// 设优先下载被拒 → 操作结果：已完成 / 失败任务回报状态冲突，客户端据此提示。
fn boost_error(error: BoostError) -> ActorError {
    match error {
        BoostError::NotFound => ActorError::NotFound,
        BoostError::Completed | BoostError::Ended | BoostError::Recording => {
            ActorError::TaskStateConflict(error.to_string())
        }
        BoostError::Db(error) => ActorError::Operation(format!("{error:#}")),
    }
}

/// 去重并剔除不存在的任务 id（批量接口「未知 id 忽略」）。
async fn existing_task_ids(
    db: &fluxdown_engine::db::Db,
    mut task_ids: Vec<String>,
) -> Result<Vec<String>, ActorError> {
    let mut seen = std::collections::HashSet::new();
    task_ids.retain(|id| seen.insert(id.clone()));
    if task_ids.is_empty() {
        return Ok(task_ids);
    }
    let known: std::collections::HashSet<String> = db
        .load_tasks_by_ids(&task_ids)
        .await
        .map_err(|error| ActorError::Operation(format!("{error:#}")))?
        .into_iter()
        .map(|task| task.task_id)
        .collect();
    task_ids.retain(|id| known.contains(id));
    Ok(task_ids)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use fluxdown_engine::site_auth::{SITE_AUTH_CONFIG_KEY, SiteCredential, serialize_store};

    use super::{
        ActorError, ActorOperation, BT_DISABLED_MESSAGE, delete_site_auth, execute_operation,
        resolve_queue_id, save_site_auth,
    };

    async fn open_db() -> (fluxdown_engine::db::Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_actor_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create actor test dir");
        let db = fluxdown_engine::db::Db::open(&dir)
            .await
            .expect("open actor test db");
        (db, dir)
    }

    #[tokio::test]
    async fn rss_actor_releases_a_site_and_wakes_its_backlog_after_cooldown() {
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
        use tokio::net::TcpListener;
        use tokio::time::{Instant, timeout};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (_, dir) = open_db().await;
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text,
                bt_config: Default::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig {
                    mode: fluxdown_engine::proxy_config::ProxyMode::None,
                    ..Default::default()
                },
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            Arc::new(fluxdown_engine::NoopSink),
            Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .unwrap();
        for path in ["first", "second"] {
            engine
                .manager
                .rss
                .create_source(
                    fluxdown_engine::model::RssSourceInfo {
                        url: format!("http://{addr}/{path}"),
                        ..Default::default()
                    },
                    None,
                )
                .await
                .unwrap();
        }
        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 32);
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let (actor, task) = super::spawn_actor(engine, selections, events, Default::default());

        let (first, _) = timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut first = BufReader::new(first);
        let mut line = String::new();
        first.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("GET /first "), "{line}");
        while line != "\r\n" {
            line.clear();
            assert_ne!(first.read_line(&mut line).await.unwrap(), 0);
        }
        assert!(
            timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
        let response_started = Instant::now();
        // Even on failure, the next same-site feed must start before the 60s tick.
        first
            .get_mut()
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let (second, _) = timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert!(response_started.elapsed() >= Duration::from_secs(1));
        line.clear();
        let mut second = BufReader::new(second);
        second.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("GET /second "), "{line}");
        drop(second);

        actor.shutdown().await.unwrap();
        assert_eq!(task.await.unwrap().errors, Vec::<String>::new());
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor RSS test directory removal failed: {error}");
        }
    }

    #[tokio::test]
    async fn default_queue_applies_only_to_unspecified_and_existing_queues() {
        let (db, dir) = open_db().await;
        db.init_default_config("/tmp").await.expect("seed config");
        db.seed_builtin_queues().await.expect("seed queues");

        assert_eq!(
            resolve_queue_id(&db, "explicit".to_owned())
                .await
                .expect("explicit passthrough"),
            "explicit"
        );
        assert_eq!(
            resolve_queue_id(&db, String::new())
                .await
                .expect("builtin default"),
            fluxdown_engine::model::MAIN_QUEUE_ID
        );

        db.insert_queue("custom", "Custom", 0, 0, 0, "", 5, 0, "")
            .await
            .expect("insert queue");
        db.set_config("default_queue_id", "custom")
            .await
            .expect("set default queue");
        assert_eq!(
            resolve_queue_id(&db, String::new())
                .await
                .expect("existing named default"),
            "custom"
        );

        db.set_config("default_queue_id", "deleted")
            .await
            .expect("set stale default");
        assert_eq!(
            resolve_queue_id(&db, String::new())
                .await
                .expect("stale default falls back"),
            "",
            "engine maps '' to the builtin main queue"
        );

        drop(db);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor test directory removal failed: {error}");
        }
    }

    /// 删除当前默认队列：配置改回主队列，新 revision 随 `ConfigChanged` 到达客户端快照；
    /// 删除其他队列不动配置。
    #[tokio::test]
    async fn deleting_the_default_queue_resets_the_setting_and_publishes_it() {
        let (_, dir) = open_db().await;
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text,
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        for id in ["chosen", "other"] {
            engine
                .db
                .insert_queue(id, id, 0, 0, 0, "", 2, 0, "")
                .await
                .expect("insert queue");
        }
        engine
            .db
            .set_config("default_queue_id", "chosen")
            .await
            .expect("choose default queue");
        let delete = |queue_id: &str| ActorOperation::DeleteQueue {
            queue_id: queue_id.to_owned(),
        };
        let published = || events.inspect(|snapshot| snapshot.config.clone());

        execute_operation(delete("other"), &mut engine, &events)
            .await
            .expect("delete unrelated queue");
        assert_eq!(
            engine
                .db
                .get_config("default_queue_id")
                .await
                .expect("read config")
                .as_deref(),
            Some("chosen")
        );
        assert_eq!(published().revision, 0, "nothing to publish");

        execute_operation(delete("chosen"), &mut engine, &events)
            .await
            .expect("delete default queue");
        let config = published();
        assert_eq!(config.revision, 1);
        assert_eq!(
            config.values.get("default_queue_id").map(String::as_str),
            Some(fluxdown_engine::model::MAIN_QUEUE_ID)
        );
        // 客户端拿到的 revision 就是库里的：下一次设置补丁不冲突。
        let patched = execute_operation(
            ActorOperation::PatchConfig {
                expected_revision: config.revision,
                values: BTreeMap::from([("default_queue_id".to_owned(), "later".to_owned())]),
            },
            &mut engine,
            &events,
        )
        .await;
        assert!(
            matches!(patched, Ok(super::ActorResult::Config(snapshot)) if snapshot.revision == 2)
        );

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor default queue test directory removal failed: {error}");
        }
    }

    #[tokio::test]
    async fn pause_all_targets_active_downloads_and_live_seeders_only() {
        let (db, dir) = open_db().await;
        // (id, status, seeding_status)
        let rows = [
            ("pending", 0, 0),
            ("downloading", 1, 0),
            ("paused", 2, 0),
            ("completed", 3, 0),
            ("failed", 4, 0),
            ("preparing", 5, 0),
            ("seeding", 3, 1),
            ("seed-queued", 3, 8),
            ("seed-user-stopped", 3, 4),
            ("seed-ratio-reached", 3, 2),
        ];
        for (id, status, seeding) in rows {
            db.insert_task(
                id,
                "magnet:?xt=urn:btih:x",
                id,
                "/tmp",
                1,
                0,
                "",
                "",
                "",
                status,
            )
            .await
            .expect("insert task");
            if seeding != 0 {
                db.update_task_seeding_status(id, seeding, "")
                    .await
                    .expect("set seeding status");
            }
        }
        let mut ids = db.pause_all_task_ids().await.expect("pause-all ids");
        ids.sort();
        assert_eq!(
            ids,
            [
                "downloading",
                "pending",
                "preparing",
                "seed-queued",
                "seeding"
            ]
        );

        drop(db);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor test directory removal failed: {error}");
        }
    }

    #[tokio::test]
    async fn site_auth_delete_and_clear_never_expose_passwords() {
        let (db, dir) = open_db().await;
        let store = BTreeMap::from([
            (
                "https://a.example".to_owned(),
                SiteCredential {
                    user: "alice".to_owned(),
                    pass: "s3cret".to_owned(),
                },
            ),
            (
                "https://b.example:8443".to_owned(),
                SiteCredential {
                    user: "bob".to_owned(),
                    pass: "hunter2".to_owned(),
                },
            ),
        ]);
        db.set_config(SITE_AUTH_CONFIG_KEY, &serialize_store(&store))
            .await
            .expect("seed credentials");

        let after_delete = delete_site_auth(&db, "https://a.example")
            .await
            .expect("delete known site");
        assert_eq!(after_delete.len(), 1);
        assert_eq!(after_delete[0].site, "https://b.example:8443");
        assert_eq!(after_delete[0].user, "bob");
        let json = serde_json::to_string(&after_delete).expect("serialize dto");
        assert!(!json.contains("hunter2"), "password must not leak: {json}");

        assert!(matches!(
            delete_site_auth(&db, "https://a.example").await,
            Err(ActorError::NotFound)
        ));

        let cleared = save_site_auth(&db, &BTreeMap::new())
            .await
            .expect("clear store");
        assert!(cleared.is_empty());
        assert_eq!(
            db.get_config(SITE_AUTH_CONFIG_KEY)
                .await
                .expect("read store")
                .as_deref(),
            Some("{}")
        );

        drop(db);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor test directory removal failed: {error}");
        }
    }

    #[test]
    fn normalize_site_accepts_bare_hosts_ports_and_urls_but_rejects_other_schemes() {
        assert_eq!(
            super::normalize_site("Example.COM").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            super::normalize_site(" example.com:8443 ").as_deref(),
            Some("https://example.com:8443")
        );
        assert_eq!(
            super::normalize_site("https://example.com:443/a.bin").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            super::normalize_site("http://nas.local:8080/a.bin").as_deref(),
            Some("http://nas.local:8080")
        );
        assert_eq!(super::normalize_site("ftp://example.com/a.bin"), None);
        assert_eq!(super::normalize_site(""), None);
    }

    #[tokio::test]
    async fn upsert_site_auth_overwrites_same_site_and_keeps_other_entries() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_site_auth_upsert_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir).await.expect("create dir");
        let db = fluxdown_engine::db::Db::open(&dir).await.expect("open db");

        let first =
            super::upsert_site_auth(&db, "https://a.example".into(), "alice".into(), "p1".into())
                .await
                .expect("insert");
        assert_eq!(
            (first.site.as_str(), first.user.as_str()),
            ("https://a.example", "alice")
        );
        super::upsert_site_auth(&db, "https://b.example".into(), "bob".into(), "p2".into())
            .await
            .expect("insert second");
        super::upsert_site_auth(
            &db,
            "https://a.example".into(),
            "alice2".into(),
            "p3".into(),
        )
        .await
        .expect("overwrite");

        let json = db
            .get_config(SITE_AUTH_CONFIG_KEY)
            .await
            .expect("read store")
            .unwrap_or_default();
        let store = fluxdown_engine::site_auth::parse_store(&json);
        assert_eq!(store.len(), 2);
        assert_eq!(store["https://a.example"].user, "alice2");
        assert_eq!(store["https://a.example"].pass, "p3");
        assert_eq!(store["https://b.example"].pass, "p2");

        drop(db);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("site auth upsert test directory removal failed: {error}");
        }
    }

    #[tokio::test]
    async fn batch_ids_are_deduplicated_and_unknown_ids_dropped() {
        let (db, dir) = open_db().await;
        db.init_default_config("/tmp").await.expect("seed config");
        db.seed_builtin_queues().await.expect("seed queues");
        for id in ["t1", "t2"] {
            db.insert_task(id, "https://example.com/a", id, "/tmp", 1, 0, "", "", "", 2)
                .await
                .expect("insert task");
        }

        let ids =
            super::existing_task_ids(&db, ["t2", "ghost", "t1", "t2"].map(str::to_owned).to_vec())
                .await
                .expect("filter ids");
        assert_eq!(ids, ["t2", "t1"]);
        assert!(
            super::existing_task_ids(&db, Vec::new())
                .await
                .expect("empty list")
                .is_empty()
        );

        drop(db);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor batch ids test directory removal failed: {error}");
        }
    }

    /// BT 被禁用时：新建 BT 任务与（整批）恢复 BT 任务必须带着明确原因失败，
    /// 而不是「failed to persist task」或无信息的成功。
    #[tokio::test]
    async fn bt_disabled_create_and_resume_report_the_reason() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_bt_disabled_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create bt disabled test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig {
                    enabled: false,
                    ..Default::default()
                },
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let magnet = "magnet:?xt=urn:btih:da39a3ee5e6b4b0d3255bfef95601890afd80709&dn=t";
        let new_task = |url: &str, torrent: Vec<u8>| {
            Box::new(super::NewTask::new(
                serde_json::from_value(serde_json::json!({ "url": url })).expect("create request"),
                torrent,
            ))
        };
        let create =
            |url: &str, torrent: Vec<u8>| ActorOperation::CreateTask(new_task(url, torrent));
        let reason = |result: Result<super::ActorResult, ActorError>| match result {
            Err(ActorError::InvalidArgument(message)) => message,
            Err(other) => panic!("unexpected error: {other}"),
            Ok(_) => panic!("operation must be rejected"),
        };

        // 新建：magnet 与种子字节都带明确原因，且不落库。
        assert_eq!(
            reason(execute_operation(create(magnet, Vec::new()), &mut engine, &events).await),
            BT_DISABLED_MESSAGE
        );
        assert_eq!(
            reason(execute_operation(create("", vec![1, 2, 3]), &mut engine, &events).await),
            BT_DISABLED_MESSAGE
        );
        assert!(
            engine
                .db
                .load_all_tasks()
                .await
                .expect("load tasks")
                .is_empty(),
            "rejected BT creation must not persist a task"
        );

        // 恢复：单任务与「整批都是 BT」的批量均带原因失败，任务保持暂停。
        engine
            .db
            .insert_task("bt-1", magnet, "t", &dir_text, 1, 0, "", "", "", 0)
            .await
            .expect("insert BT task");
        engine
            .db
            .update_task_status("bt-1", 2, "")
            .await
            .expect("pause BT task");
        assert_eq!(
            reason(
                execute_operation(
                    ActorOperation::ResumeTask {
                        task_id: "bt-1".to_owned()
                    },
                    &mut engine,
                    &events
                )
                .await
            ),
            BT_DISABLED_MESSAGE
        );
        assert_eq!(
            reason(
                execute_operation(
                    ActorOperation::ResumeTasks {
                        task_ids: vec!["bt-1".to_owned()]
                    },
                    &mut engine,
                    &events
                )
                .await
            ),
            BT_DISABLED_MESSAGE
        );
        let task = engine
            .db
            .load_task_by_id("bt-1")
            .await
            .expect("load task")
            .expect("task exists");
        assert_eq!(task.status, 2, "rejected resume leaves the task paused");

        // 重新下载：新建会被拒绝，所以原任务和文件都不能先删掉，新旧两种客户端一样。
        let file = dir.join("t");
        tokio::fs::write(&file, b"kept")
            .await
            .expect("write output");
        engine
            .db
            .update_task_status("bt-1", 3, "")
            .await
            .expect("complete BT task");
        for fallback in [
            super::RestartFallback::DeleteOnly,
            super::RestartFallback::Replace(new_task(magnet, Vec::new())),
        ] {
            let restart = ActorOperation::RestartMissingFile {
                task_id: "bt-1".to_owned(),
                fallback,
            };
            assert_eq!(
                reason(execute_operation(restart, &mut engine, &events).await),
                BT_DISABLED_MESSAGE
            );
            assert!(
                engine
                    .db
                    .load_task_by_id("bt-1")
                    .await
                    .expect("load task")
                    .is_some(),
                "a rejected redownload keeps the task and its link"
            );
            assert_eq!(tokio::fs::read(&file).await.expect("kept output"), b"kept");
        }

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor bt disabled test directory removal failed: {error}");
        }
    }

    #[tokio::test]
    async fn invalid_protocol_proxy_rejects_the_whole_patch_without_exposing_credentials() {
        let (_, dir) = open_db().await;
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text,
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let operation = |ed2k: &str| ActorOperation::PatchConfig {
            expected_revision: 0,
            values: BTreeMap::from([
                ("proxy_protocol_ed2k".to_owned(), ed2k.to_owned()),
                ("proxy_protocol_http".to_owned(), "direct://".to_owned()),
            ]),
        };
        let invalid = execute_operation(
            operation("http://alice:proxy-secret@relay.test:8080"),
            &mut engine,
            &events,
        )
        .await;
        assert!(matches!(
            &invalid,
            Err(ActorError::InvalidArgument(message))
                if message.starts_with("proxy_protocol_ed2k:")
                    && !message.contains("alice") && !message.contains("proxy-secret")
        ));
        for key in ["proxy_protocol_ed2k", "proxy_protocol_http"] {
            assert_eq!(engine.db.get_config(key).await.expect("read config"), None);
        }
        let valid = execute_operation(
            ActorOperation::PatchConfig {
                expected_revision: 0,
                values: BTreeMap::from([(
                    "proxy_protocol_http".to_owned(),
                    "direct://".to_owned(),
                )]),
            },
            &mut engine,
            &events,
        )
        .await;
        assert!(
            matches!(valid, Ok(super::ActorResult::Config(snapshot)) if snapshot.revision == 1)
        );
        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor proxy test directory removal failed: {error}");
        }
    }

    /// 防吸血的 19 个设置键全部热生效：patch 之后 guard 配置立即变化，只读节奏（BT 会话）不被触碰；
    /// 其余 `bt_*` 键的 patch 不影响 guard 配置。
    #[cfg(feature = "bt")]
    #[tokio::test]
    async fn bt_guard_settings_apply_live_through_a_config_patch() {
        use fluxdown_engine::bt_guard::{DownloadingMaxAction, RuleMode};
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_guard_patch_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create guard patch test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        assert_eq!(
            *engine.manager.bt_guard().config(),
            fluxdown_engine::bt_guard::BtGuardConfig::default()
        );

        let patch = |pairs: &[(&str, &str)]| ActorOperation::PatchConfig {
            expected_revision: 0,
            values: pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        };
        let revision_of = |result: Result<super::ActorResult, ActorError>| match result {
            Ok(super::ActorResult::Config(snapshot)) => snapshot.revision,
            Ok(_) => panic!("unexpected actor result"),
            Err(error) => panic!("patch failed: {error}"),
        };
        // An invalid rule must not partially commit other settings in the same patch.
        assert!(matches!(
            execute_operation(
                patch(&[("bt_guard_enabled", "false"), ("bt_file_rule_policy", "{}")]),
                &mut engine,
                &events
            )
            .await,
            Err(ActorError::InvalidArgument(_))
        ));
        assert_eq!(
            engine
                .db
                .get_config("bt_guard_enabled")
                .await
                .expect("read guard"),
            None
        );
        let first = revision_of(
            execute_operation(
                patch(&[
                    ("bt_guard_enabled", "false"),
                    ("bt_guard_rule_excessive", "enforce"),
                    ("bt_guard_rule_rerequest", "off"),
                    ("bt_guard_rule_rewind", "enforce"),
                    ("bt_guard_rule_lag", "off"),
                    ("bt_guard_rule_fingerprint", "enforce"),
                    ("bt_guard_cloud_mode", "enforce"),
                    ("bt_guard_excess_ratio_pct", "350"),
                    ("bt_guard_min_torrent_mib", "0"),
                    ("bt_guard_rewind_tolerance_pct", "15"),
                    ("bt_guard_throttle_kib", "128"),
                    ("bt_guard_ban_base_hours", "2"),
                    ("bt_guard_ban_max_days", "9"),
                    ("bt_guard_downloading_max_action", "ban"),
                    ("bt_guard_skip_private", "false"),
                    ("bt_guard_skip_lan", "false"),
                    ("bt_guard_ipv6_prefix", "48"),
                    ("bt_guard_filter_urls", "https://a.test/list.txt"),
                    ("bt_guard_cloud_enabled", "false"),
                    ("bt_guard_report_enabled", "true"),
                ]),
                &mut engine,
                &events,
            )
            .await,
        );
        let config = engine.manager.bt_guard().config();
        assert!(!config.enabled);
        assert_eq!(config.rule_excessive, RuleMode::Enforce);
        assert_eq!(config.rule_rerequest, RuleMode::Off);
        assert_eq!(config.rule_rewind, RuleMode::Enforce);
        assert_eq!(config.rule_lag, RuleMode::Off);
        assert_eq!(config.rule_fingerprint, RuleMode::Enforce);
        assert_eq!(config.cloud_mode, RuleMode::Enforce);
        assert_eq!(config.excess_ratio_pct, 350);
        assert_eq!(config.min_torrent_mib, 0);
        assert_eq!(config.rewind_tolerance_pct, 15);
        assert_eq!(config.throttle_kib, 128);
        assert_eq!(config.ban_base_hours, 2);
        assert_eq!(config.ban_max_days, 9);
        assert_eq!(config.downloading_max_action, DownloadingMaxAction::Ban);
        assert!(!config.skip_private && !config.skip_lan && !config.cloud_enabled);
        assert_eq!(config.ipv6_prefix, 48);
        assert_eq!(config.filter_urls, "https://a.test/list.txt");
        assert!(config.report_enabled);
        assert!(
            !engine.manager.bt_guard().session_active(),
            "patching guard settings never creates or rebuilds a BT session"
        );

        // 其余 bt_* 键的 patch 不改 guard 配置。
        let mut op = patch(&[("bt_seed_max_active", "3")]);
        if let ActorOperation::PatchConfig {
            expected_revision, ..
        } = &mut op
        {
            *expected_revision = first;
        }
        let revision = revision_of(execute_operation(op, &mut engine, &events).await);
        assert_eq!(*engine.manager.bt_guard().config(), *config);
        let key = fluxdown_engine::bt_file_rule::KEY;
        let legacy = r#"{"enabled":true,"includeExtensions":["mp4"],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":true}"#;
        let saved = super::patch_config(
            &mut engine,
            &events,
            revision,
            [(key.to_owned(), legacy.to_owned())].into(),
        )
        .await
        .unwrap();
        let stored = engine.db.get_config(key).await.unwrap().unwrap();
        assert_eq!(saved.values.get(key), Some(&stored));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stored).unwrap()["formatVersion"],
            1
        );
        let future = stored.replace("\"formatVersion\":1", "\"formatVersion\":2");
        engine.db.set_config(key, &future).await.unwrap();
        for value in ["", legacy, &stored] {
            let mixed = [
                (key.to_owned(), value.to_owned()),
                ("bt_seed_max_active".to_owned(), "4".to_owned()),
            ]
            .into();
            assert!(matches!(
                super::patch_config(&mut engine, &events, saved.revision, mixed).await,
                Err(ActorError::InvalidArgument(_))
            ));
            assert_eq!(
                engine.db.get_config(key).await.unwrap(),
                Some(future.clone())
            );
            assert_eq!(
                engine
                    .db
                    .get_config("bt_seed_max_active")
                    .await
                    .unwrap()
                    .as_deref(),
                Some("3")
            );
        }
        let other = [("bt_seed_max_active".to_owned(), "4".to_owned())].into();
        let updated = super::patch_config(&mut engine, &events, saved.revision, other)
            .await
            .unwrap();
        assert_eq!(updated.values.get(key), Some(&future));

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor guard patch test directory removal failed: {error}");
        }
    }

    /// peer 行 → DTO：有防吸血研判时带出全部新字段，没有时保持旧字段与默认值。
    #[cfg(feature = "bt")]
    #[test]
    fn peer_rows_carry_the_guard_insight_into_the_dto() {
        use fluxdown_engine::bt_guard::PeerInsight;
        let row = |insight| fluxdown_engine::bt_status::PeerRow {
            addr: "203.0.113.9:6881".to_owned(),
            client: "Xunlei".to_owned(),
            transport: "tcp".to_owned(),
            downloaded: 1,
            uploaded: 2,
            down_bps: 3,
            up_bps: 4,
            country: Some("CN".to_owned()),
            insight,
        };
        let plain = super::peer_row_to_dto(row(None));
        assert_eq!(plain.addr, "203.0.113.9:6881");
        assert_eq!((plain.downloaded, plain.uploaded), (1, 2));
        assert_eq!(plain.country.as_deref(), Some("CN"));
        assert_eq!(plain.action, "allow");
        assert!(plain.ip_group.is_empty() && plain.suspicion.is_none() && plain.rules.is_empty());
        assert!(!plain.observe_only);

        let flagged = super::peer_row_to_dto(row(Some(PeerInsight {
            ip_group: "203.0.113.9".to_owned(),
            group_delivered_bytes: 4096,
            suspicion: "strong",
            rules: vec!["excessive", "rerequest"],
            action: "banned",
            observe_only: true,
        })));
        assert_eq!(flagged.ip_group, "203.0.113.9");
        assert_eq!(flagged.group_delivered_bytes, 4096);
        assert_eq!(flagged.suspicion.as_deref(), Some("strong"));
        assert_eq!(flagged.rules, vec!["excessive", "rerequest"]);
        assert_eq!(flagged.action, "banned");
        assert!(flagged.observe_only);
    }

    /// `daemon.task.setSegments`：暂停任务改线程数后落库且状态不变；不存在 / 已完成任务
    /// 映射为 `NotFound`，不改库。
    #[tokio::test]
    async fn set_task_segments_updates_paused_task_and_rejects_missing_or_completed() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_set_segments_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create set segments test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let set = |task_id: &str, segments: i32| ActorOperation::SetTaskSegments {
            task_id: task_id.to_owned(),
            segments,
        };
        for (id, status) in [("paused", 2), ("done", 3)] {
            engine
                .db
                .insert_task(
                    id,
                    "https://example.invalid/a.bin",
                    "a.bin",
                    &dir_text,
                    8,
                    0,
                    "",
                    "",
                    "",
                    status,
                )
                .await
                .expect("insert task");
        }

        execute_operation(set("paused", 1), &mut engine, &events)
            .await
            .expect("paused task accepts new segments");
        let paused = engine
            .db
            .load_task_by_id("paused")
            .await
            .expect("load paused")
            .expect("paused exists");
        assert_eq!((paused.segments, paused.status), (1, 2));

        for id in ["missing", "done"] {
            assert!(matches!(
                execute_operation(set(id, 4), &mut engine, &events).await,
                Err(ActorError::NotFound)
            ));
        }
        let done = engine
            .db
            .load_task_by_id("done")
            .await
            .expect("load done")
            .expect("done exists");
        assert_eq!(done.segments, 8, "completed task keeps its segments");

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor set segments test directory removal failed: {error}");
        }
    }

    /// `daemon.task.ed2kStatus` 对未在运行的任务给出块进度 / 线程数设置 / 网络设置；改线程数
    /// 不动任务状态；`daemon.ed2k.nodesSubscription.refresh` 的提交只在成功时替换缓存。
    #[cfg(feature = "ed2k")]
    #[tokio::test]
    async fn ed2k_status_reads_idle_task_and_nodes_commit_keeps_cache_on_failure() {
        const LINK: &str = "ed2k://|file|a.bin|20000000|0123456789ABCDEF0123456789ABCDEF|/";
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_ed2k_status_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create ed2k status test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        for (id, url) in [("ed2k", LINK), ("http", "https://example.invalid/a.bin")] {
            engine
                .db
                .insert_task(id, url, "a.bin", &dir_text, 0, 0, "", "", "", 2)
                .await
                .expect("insert task");
        }
        let status = |task_id: &str| ActorOperation::Ed2kStatus {
            task_id: task_id.to_owned(),
        };

        engine
            .db
            .set_config_batch_atomic(&BTreeMap::from([
                (
                    "ed2k_server_list".to_owned(),
                    "1.1.1.1:4661,2.2.2.2:4661".to_owned(),
                ),
                (
                    "ed2k_server_sub_cache".to_owned(),
                    "2.2.2.2:4661,3.3.3.3:4661".to_owned(),
                ),
            ]))
            .await
            .expect("seed servers");
        let Ok(super::ActorResult::Ed2kStatus(idle)) =
            execute_operation(status("ed2k"), &mut engine, &events).await
        else {
            panic!("ed2k status of a paused task");
        };
        assert_eq!(idle.phase, fluxdown_protocol::Ed2kTaskPhase::Idle);
        assert_eq!(idle.file_hash, "0123456789abcdef0123456789abcdef");
        // 20 MB / 9.28 MB 每块 = 3 块，尚无已校验块。
        assert_eq!((idle.parts_total, idle.parts_done), (3, 0));
        assert_eq!((idle.segments, idle.max_sources), (0, 4));
        assert!(idle.peers.is_empty() && idle.servers.is_empty());
        assert_eq!(idle.network.id, fluxdown_protocol::Ed2kIdKind::None);
        assert!(idle.network.kad_enabled && idle.network.upnp_enabled);
        // 手填与订阅列表合并去重。
        assert_eq!(idle.network.server_count, 3);
        assert_eq!(idle.network.kad_nodes, 0);

        for id in ["http", "missing"] {
            assert!(matches!(
                execute_operation(status(id), &mut engine, &events).await,
                Err(ActorError::InvalidArgument(_))
            ));
        }

        execute_operation(
            ActorOperation::SetTaskSegments {
                task_id: "ed2k".to_owned(),
                segments: 6,
            },
            &mut engine,
            &events,
        )
        .await
        .expect("segments accepted");
        let Ok(super::ActorResult::Ed2kStatus(resized)) =
            execute_operation(status("ed2k"), &mut engine, &events).await
        else {
            panic!("ed2k status after resizing");
        };
        assert_eq!((resized.segments, resized.max_sources), (6, 6));
        let task = engine
            .db
            .load_task_by_id("ed2k")
            .await
            .expect("load task")
            .expect("task exists");
        assert_eq!(task.status, 2, "resizing does not resume a paused task");

        let fetched = |ok_sources: usize, nodes_dat: Vec<u8>, node_count: usize| {
            fluxdown_engine::ed2k::kad::NodesFetchOutcome {
                nodes_dat,
                node_count,
                ok_sources,
                total_sources: 2,
                error: if ok_sources == 0 {
                    "a: timeout; b: http status 404".to_owned()
                } else {
                    String::new()
                },
            }
        };
        // 经 actor 的提交路径：落库后必须把新的只读键广播给已连接的客户端。
        let (ack, committed) = tokio::sync::oneshot::channel();
        super::commit_maintenance(
            super::MaintenanceEvent::Ed2kNodes {
                outcome: fetched(1, vec![1, 2, 3], 42),
                ack,
            },
            &mut engine,
            &events,
            &tokio::sync::mpsc::unbounded_channel().0,
        )
        .await;
        let Ok(Ok(super::ActorResult::Ed2kNodesRefresh(committed))) = committed.await else {
            panic!("nodes commit acknowledged");
        };
        assert_eq!(
            events.inspect(|snapshot| snapshot.config.values.get("ed2k_nodes_dat_count").cloned()),
            Some("42".to_owned()),
            "clients learn the new count through ConfigChanged"
        );
        assert!(committed.success);
        assert_eq!((committed.node_count, committed.ok_sources), (42, 1));
        assert!(committed.updated_at > 0);

        let failed = super::commit_ed2k_nodes(fetched(0, Vec::new(), 0), &mut engine)
            .await
            .expect("commit failed fetch");
        assert!(!failed.success);
        assert_eq!(failed.error, "a: timeout; b: http status 404");
        // 失败不清空缓存：条数与更新时间沿用上次成功的值。
        assert_eq!(
            (failed.node_count, failed.updated_at),
            (42, committed.updated_at)
        );
        let cache = engine
            .db
            .get_config("ed2k_nodes_dat_cache")
            .await
            .expect("read cache");
        assert_eq!(cache.as_deref(), Some("AQID"));
        let Ok(super::ActorResult::Ed2kStatus(cached)) =
            execute_operation(status("ed2k"), &mut engine, &events).await
        else {
            panic!("ed2k status after nodes commit");
        };
        assert_eq!(cached.network.kad_nodes, 42);

        // Kad 引导的提交：存活节点并入已知节点缓存并广播新条数；没有节点可并入时缓存不动。
        let contact = |last: u8| fluxdown_engine::ed2k::kad::proto::Contact {
            id: fluxdown_engine::ed2k::kad::proto::KadId([last; 16]),
            endpoint: fluxdown_engine::ed2k::kad::proto::Endpoint {
                ip: std::net::Ipv4Addr::new(10, 0, 0, last),
                udp_port: 4672,
                tcp_port: 4662,
            },
            version: 9,
        };
        let bootstrapped = super::commit_ed2k_kad_bootstrap(
            fluxdown_engine::ed2k::kad::BootstrapReport {
                contacted: 2,
                responded: 1,
                discovered: 1,
                contacts: vec![contact(1), contact(2)],
                ..Default::default()
            },
            &mut engine,
            &events,
        )
        .await
        .expect("commit bootstrap");
        assert_eq!((bootstrapped.responded, bootstrapped.node_count), (1, 2));
        assert_eq!(
            events.inspect(|snapshot| snapshot.config.values.get("ed2k_nodes_dat_count").cloned()),
            Some("2".to_owned())
        );
        let unreachable = super::commit_ed2k_kad_bootstrap(
            fluxdown_engine::ed2k::kad::BootstrapReport {
                contacted: 2,
                ..Default::default()
            },
            &mut engine,
            &events,
        )
        .await
        .expect("commit unreachable bootstrap");
        assert_eq!((unreachable.responded, unreachable.node_count), (0, 2));

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor ed2k status test directory removal failed: {error}");
        }
    }

    #[tokio::test]
    async fn desktop_redownload_prefers_queued_completion_to_ready_timeout() {
        use super::{EngineEvent, next_engine_event};

        let mut timers = tokio::task::JoinSet::new();
        let timer = timers.spawn(async { ("task".into(), 7) });
        while !timer.is_finished() {
            tokio::task::yield_now().await;
        }
        let event = next_engine_event(std::future::ready(()), &mut timers).await;
        assert!(
            matches!(event, EngineEvent::Wake(())),
            "queued completion must beat a ready timeout"
        );
    }

    #[tokio::test]
    async fn desktop_redownload_timeout_retains_task_and_files() {
        desktop_redownload_while_worker_is_finishing(false).await;
    }

    #[tokio::test]
    async fn desktop_redownload_restarts_missing_file_after_worker_stops() {
        desktop_redownload_while_worker_is_finishing(true).await;
    }

    #[tokio::test]
    async fn desktop_redownload_keeps_shared_file_owned_by_another_task() {
        use std::sync::Arc;

        use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};

        let dir = std::env::temp_dir().join(format!("fluxdown_shared_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&dir).await.unwrap();
        let save_dir = dir.to_string_lossy().into_owned();
        let mut engine = Engine::new(
            EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: save_dir.clone(),
                app_data_dir: save_dir.clone(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            Arc::new(NoopSink),
            Arc::new(NoopSelection),
        )
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/shared.bin", listener.local_addr().unwrap());
        let original = dir.join("shared.bin");
        tokio::fs::write(&original, b"original").await.unwrap();
        for task_id in ["owner", "duplicate"] {
            engine
                .db
                .insert_task(task_id, &url, "shared.bin", &save_dir, 1, 8, "", "", "", 3)
                .await
                .unwrap();
        }
        engine
            .db
            .set_exists_decision("duplicate", "sha256-reuse")
            .await
            .unwrap();
        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 32);
        let result = super::execute_operation(
            ActorOperation::RestartMissingFile {
                task_id: "duplicate".into(),
                fallback: super::RestartFallback::DeleteOnly,
            },
            &mut engine,
            &events,
        )
        .await
        .unwrap();

        assert!(matches!(result, super::ActorResult::Boolean(false)));
        assert!(
            engine
                .db
                .load_task_by_id("duplicate")
                .await
                .unwrap()
                .is_some()
        );
        let owner = engine.db.load_task_by_id("owner").await.unwrap().unwrap();
        assert_eq!((owner.status, owner.file_name.as_str()), (3, "shared.bin"));
        assert_eq!(tokio::fs::read(&original).await.unwrap(), b"original");

        // 文件还在的普通任务：同一次操作里删旧并按原名新建，调用方断线也不会丢链接。
        tokio::fs::write(dir.join("single.bin"), b"finished")
            .await
            .unwrap();
        engine
            .db
            .insert_task("single", &url, "single.bin", &save_dir, 1, 8, "", "", "", 3)
            .await
            .unwrap();
        let mut replacement = super::NewTask::new(
            serde_json::from_value(serde_json::json!({
                "url": url, "fileName": "single.bin", "saveDir": save_dir, "startPaused": true,
            }))
            .unwrap(),
            Vec::new(),
        );
        replacement.fresh_download = true;
        let result = super::execute_operation(
            ActorOperation::RestartMissingFile {
                task_id: "single".into(),
                fallback: super::RestartFallback::Replace(Box::new(replacement)),
            },
            &mut engine,
            &events,
        )
        .await
        .unwrap();
        let super::ActorResult::Created(created) = result else {
            panic!("the host must create the replacement itself");
        };
        assert!(engine.db.load_task_by_id("single").await.unwrap().is_none());
        assert!(!dir.join("single.bin").exists());
        let created = engine.db.load_task_by_id(&created).await.unwrap().unwrap();
        assert_eq!(
            (created.url.as_str(), created.file_name.as_str()),
            (url.as_str(), "single.bin")
        );
        engine.manager.shutdown().await;
        engine.db.close().await;
        drop(engine);
        tokio::fs::remove_dir_all(dir).await.unwrap();
    }

    async fn desktop_redownload_while_worker_is_finishing(worker_finishes: bool) {
        use std::{sync::Arc, time::Duration};

        use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};
        use fluxdown_protocol::{
            ApplicationErrorCode, ErrorReason, RequestId, RpcRequest, RpcResponse,
        };
        use tokio::{
            io::{AsyncReadExt as _, AsyncWriteExt as _},
            net::TcpListener,
        };

        let dir =
            std::env::temp_dir().join(format!("fluxdown_redownload_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create test dir");
        let save_dir = dir.to_string_lossy().into_owned();
        let mut engine = Engine::new(
            EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: save_dir.clone(),
                app_data_dir: save_dir.clone(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            Arc::new(NoopSink),
            Arc::new(NoopSelection),
        )
        .await
        .expect("engine");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("test server");
        let address = listener.local_addr().expect("test address");
        let id = engine
            .manager
            .create_task(fluxdown_engine::download_manager::NewTaskSpec {
                url: format!("http://{address}/sample.bin"),
                file_name: "sample.bin".into(),
                save_dir,
                hint_file_size: 5,
                segments: 1,
                ..Default::default()
            })
            .await
            .expect("start task");
        let mut socket = tokio::time::timeout(Duration::from_secs(5), async {
            let (mut socket, _) = listener.accept().await.expect("accept download");
            assert!(socket.read_u8().await.is_ok(), "download sent a request");
            socket
        })
        .await
        .expect("worker reached the test server");
        // Model a terminal state published while that generation still owns its
        // worker. Keep the HTTP connection open without sending response headers.
        let partial = dir.join("sample.bin.fdownloading");
        if !worker_finishes {
            // The stalled worker never receives data, so the earlier attempt's partial stays.
            // A finishing worker creates its own partial on the first byte and never claims one
            // that appeared while it waited for headers.
            tokio::fs::write(&partial, b"saved")
                .await
                .expect("write partial");
        }
        let db = engine.db.clone();
        db.update_task_progress(&id, 5).await.expect("progress");
        db.insert_segments(&id, &[(0, 0, 9)])
            .await
            .expect("checkpoint");
        if worker_finishes {
            db.update_task_status(&id, 3, "")
                .await
                .expect("completed state");
            assert!(db.update_task_file_missing(&id, true).await.unwrap());
        } else {
            db.update_task_status(&id, 4, "original error")
                .await
                .expect("terminal state");
        }

        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 32);
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let blobs = Arc::new(
            crate::blob_store::BlobStore::open(dir.join("blobs"))
                .await
                .expect("blobs"),
        );
        let (actor, actor_task) = super::spawn_actor(
            engine,
            selections.clone(),
            events.clone(),
            tokio_util::sync::CancellationToken::new(),
        );
        let service = crate::service::DaemonService::new(
            crate::service_hello("redownload-test", Vec::new()),
            events.clone(),
            selections,
            blobs,
            actor.clone(),
            db.clone(),
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        let request = RpcRequest::new(
            RequestId::Integer(1),
            fluxdown_protocol::method::DAEMON_TASK_RESTART_FILE,
            Some(serde_json::json!({ "taskId": &id, "recreateIfPresent": true })),
        );
        let (response, ()) = tokio::join!(
            biased;
            service.call("redownload-test", true, request),
            async {
                // This command is sent after the RPC and must not queue behind the worker.
                tokio::time::timeout(
                    Duration::from_secs(3),
                    actor.execute(ActorOperation::PauseTask { task_id: "other-task".into() }),
                ).await.expect("actor stays responsive").expect("pause command");
                if worker_finishes {
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nsaved")
                        .await.expect("release old worker");
                } else {
                    tokio::time::pause();
                    tokio::time::advance(super::REDOWNLOAD_STOP_TIMEOUT).await;
                    tokio::time::resume();
                }
            }
        );

        let kept = db.load_task_by_id(&id).await.expect("load original task");
        let segments = db
            .load_segments(&id)
            .await
            .expect("load original checkpoint");
        let saved = tokio::fs::read(&partial).await;
        let product = tokio::fs::read(dir.join("sample.bin")).await;
        actor.shutdown().await.expect("shutdown actor");
        assert_eq!(
            actor_task.await.expect("join actor").errors,
            Vec::<String>::new()
        );
        drop(socket);
        drop(listener);
        drop(service);
        drop(db);
        // Windows may still hold engine files briefly after shutdown; cleanup is best-effort.
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor redownload test directory removal failed: {error}");
        }

        if worker_finishes {
            let RpcResponse::Success(response) = response else {
                panic!("redownload must continue after the writer finishes");
            };
            assert_eq!(response.result, serde_json::json!(false));
            assert_eq!(kept.expect("restart same task").task_id, id);
            assert_eq!(product.expect("keep the finished file"), b"saved");
            assert!(segments.is_empty(), "reset the old checkpoint");
            return;
        }
        let RpcResponse::Failure(response) = response else {
            panic!("redownload must not authorize recreation");
        };
        let data = response.error.data.expect("typed RPC error");
        assert_eq!(data.code, ApplicationErrorCode::Conflict);
        assert_eq!(data.reason, Some(ErrorReason::TaskRestartTimeout));
        assert!(!data.retryable);
        let task = kept.expect("keep original task");
        assert_eq!((task.status, task.downloaded_bytes), (4, 5));
        assert_eq!(task.error_message, "original error");
        assert_eq!(saved.expect("keep original partial"), b"saved");
        assert_eq!(segments.len(), 1, "keep original checkpoint");
    }

    #[cfg(feature = "bt")]
    #[tokio::test]
    async fn completed_torrent_rpc_verifies_artifact_and_requests_file_selection() {
        use std::{sync::Arc, time::Duration};

        use fluxdown_engine::{
            Engine, EngineConfig,
            bt_config::BtConfig,
            bt_local_seed::{TorrentBuildOptions, build_torrent},
        };
        use fluxdown_protocol::{
            DaemonEvent, RequestId, RpcRequest, RpcResponse, SelectionKind, ServiceEvent, method,
        };
        use serde_json::json;

        let dir =
            std::env::temp_dir().join(format!("fluxdown-import-rpc-{}", uuid::Uuid::new_v4()));
        let files = dir.join("payload");
        tokio::fs::create_dir_all(&files).await.unwrap();
        for name in ["first.txt", "second.txt"] {
            tokio::fs::write(files.join(name), name).await.unwrap();
        }
        let torrent = build_torrent(
            &files,
            &TorrentBuildOptions {
                private: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        tokio::fs::remove_dir_all(files).await.unwrap();
        tokio::fs::write(dir.join("downloaded.torrent"), &torrent)
            .await
            .unwrap();
        let save_dir = dir.to_string_lossy().into_owned();
        let address = std::net::TcpListener::bind(("::", 0)).unwrap();
        let port = address.local_addr().unwrap().port();
        drop(address);
        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 32);
        let mut frames = events.subscribe();
        let selections = crate::selection::DaemonSelection::new(events.clone());
        selections.subscribe("artifact-test".into());
        let engine = Engine::new(
            EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: save_dir.clone(),
                app_data_dir: save_dir.clone(),
                bt_config: BtConfig {
                    enable_dht: false,
                    enable_upnp: false,
                    enable_utp: false,
                    enable_lsd: false,
                    port_start: port,
                    port_end: port,
                    ..Default::default()
                },
                proxy_config: Default::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            Arc::new(crate::event_hub::DaemonEngineEventSink(events.clone())),
            Arc::new(selections.clone()),
        )
        .await
        .unwrap();
        let db = engine.db.clone();
        let original_checksum = format!("md5={:032x}", 1);
        db.insert_task(
            "artifact",
            "https://example.invalid/downloaded.torrent",
            "downloaded.torrent",
            &save_dir,
            1,
            i64::try_from(torrent.len()).unwrap(),
            "",
            "",
            &original_checksum,
            1,
        )
        .await
        .unwrap();
        db.update_task_status("artifact", 3, "").await.unwrap();
        let source = db.load_task_by_id("artifact").await.unwrap().unwrap();
        events.publish(DaemonEvent::TaskChanged(
            fluxdown_engine_protocol::task_info_to_dto(source),
        ));
        let (actor, actor_task) = super::spawn_actor(
            engine,
            selections.clone(),
            events.clone(),
            tokio_util::sync::CancellationToken::new(),
        );
        let blobs = Arc::new(
            crate::blob_store::BlobStore::open(dir.join("blobs"))
                .await
                .unwrap(),
        );
        let service = crate::service::DaemonService::new(
            crate::service_hello("artifact-test", Vec::new()),
            events,
            selections.clone(),
            blobs,
            actor.clone(),
            db.clone(),
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        let call = |method, params| {
            service.call(
                "artifact-test",
                true,
                RpcRequest::new(RequestId::Integer(1), method, Some(params)),
            )
        };
        let artifact = dir.join("downloaded.torrent");
        tokio::fs::write(&artifact, b"<html>Download authorization expired</html>")
            .await
            .unwrap();
        let rejected = call(
            method::DAEMON_TASK_CREATE_FROM_TORRENT,
            json!({ "taskId": "artifact" }),
        )
        .await;
        let tasks_after_rejection = db.load_all_tasks().await.unwrap();
        tokio::fs::write(&artifact, &torrent).await.unwrap();

        let imported = call(
            method::DAEMON_TASK_CREATE_FROM_TORRENT,
            json!({
                "taskId": "artifact",
            }),
        )
        .await;
        let selection = if matches!(&imported, RpcResponse::Success(_)) {
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Ok(frame) = frames.recv().await {
                    if let ServiceEvent::Daemon(DaemonEvent::SelectionPending(selection)) =
                        &frame.event
                    {
                        return Some(selection.clone());
                    }
                }
                None
            })
            .await
            .expect("wait for file selection")
        } else {
            None
        };
        actor.shutdown().await.unwrap();
        assert_eq!(actor_task.await.unwrap().errors, Vec::<String>::new());
        drop(service);
        db.close().await;
        tokio::fs::remove_dir_all(&dir).await.unwrap();

        let RpcResponse::Failure(rejected) = rejected else {
            panic!("invalid torrent metainfo should fail before creating a task: {rejected:?}");
        };
        let data = rejected.error.data.unwrap();
        assert_eq!(
            data.code,
            fluxdown_protocol::ApplicationErrorCode::InvalidArgument
        );
        assert_eq!(data.field.as_deref(), Some("taskId"));
        assert_eq!(tasks_after_rejection.len(), 1);
        assert_eq!(tasks_after_rejection[0].task_id, "artifact");

        let RpcResponse::Success(imported) = imported else {
            panic!("completed torrent should be imported: {imported:?}");
        };
        let selection = selection.expect("selection event");
        assert_eq!(imported.result["taskId"], selection.task_id);
        let SelectionKind::Bt {
            files,
            save_dir: selected_dir,
        } = selection.kind
        else {
            panic!("import should offer BitTorrent file selection");
        };
        assert_eq!(selected_dir, save_dir);
        assert_eq!(files.len(), 2);
    }

    /// `daemon.task.createFromTorrentUrl`：取回种子时带上请求身份与已存站点凭据，并以种子内容建
    /// BT 任务；取不到有效种子时不留下任务（#1415）。
    #[cfg(feature = "bt")]
    #[tokio::test]
    async fn torrent_url_rpc_creates_a_bt_task_from_the_fetched_metainfo() {
        use std::sync::Arc;

        use axum::{Router, http::HeaderMap, http::StatusCode, routing::get};
        use fluxdown_engine::{Engine, EngineConfig};
        use fluxdown_protocol::{ApplicationErrorCode, RequestId, RpcRequest, RpcResponse, method};
        use serde_json::json;

        const TORRENT: &[u8] =
            b"d4:infod6:lengthi5e4:name1:t12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAee";
        let app = Router::new()
            .route(
                "/seed.torrent",
                get(|headers: HeaderMap| async move {
                    let expected = [
                        ("cookie", "session=1"),
                        ("referer", "http://site.example/"),
                        ("user-agent", "torrent-test"),
                        // user:pass
                        ("authorization", "Basic dXNlcjpwYXNz"),
                    ];
                    let authorized = expected.iter().all(|(name, value)| {
                        headers.get(*name).is_some_and(|actual| actual == value)
                    });
                    if authorized {
                        (StatusCode::OK, TORRENT)
                    } else {
                        (StatusCode::UNAUTHORIZED, b"".as_slice())
                    }
                }),
            )
            .route("/login.torrent", get(|| async { "<html>login</html>" }))
            .route("/broken.torrent", get(|| async { "d4:infodee" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        let dir =
            std::env::temp_dir().join(format!("fluxdown-torrent-url-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let save_dir = dir.to_string_lossy().into_owned();
        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 32);
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let engine = Engine::new(
            EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: save_dir.clone(),
                app_data_dir: save_dir.clone(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            Arc::new(crate::event_hub::DaemonEngineEventSink(events.clone())),
            Arc::new(selections.clone()),
        )
        .await
        .unwrap();
        let db = engine.db.clone();
        db.set_config(
            fluxdown_engine::site_auth::SITE_AUTH_CONFIG_KEY,
            &json!({ base.as_str(): { "user": "user", "pass": "pass" } }).to_string(),
        )
        .await
        .unwrap();
        let (actor, actor_task) = super::spawn_actor(
            engine,
            selections.clone(),
            events.clone(),
            tokio_util::sync::CancellationToken::new(),
        );
        let blobs = Arc::new(
            crate::blob_store::BlobStore::open(dir.join("blobs"))
                .await
                .unwrap(),
        );
        let service = crate::service::DaemonService::new(
            crate::service_hello("torrent-url-test", Vec::new()),
            events,
            selections,
            blobs,
            actor.clone(),
            db.clone(),
            dir.clone(),
            #[cfg(feature = "plugins")]
            None,
        );
        let create = |path: &str| {
            let params = json!({
                "request": {
                    "url": format!("{base}{path}"),
                    "cookies": "session=1",
                    "referrer": "http://site.example/",
                    "userAgent": "torrent-test",
                    "startPaused": true,
                },
                "unattended": true,
            });
            service.call(
                "torrent-url-test",
                true,
                RpcRequest::new(
                    RequestId::Integer(1),
                    method::DAEMON_TASK_CREATE_FROM_TORRENT_URL,
                    Some(params),
                ),
            )
        };

        let mut rejections = Vec::new();
        for path in ["/missing.torrent", "/login.torrent", "/broken.torrent"] {
            rejections.push((path, create(path).await));
        }
        let tasks_after_rejections = db.load_all_tasks().await.unwrap();
        let created = create("/seed.torrent").await;
        let tasks = db.load_all_tasks().await.unwrap();
        let mut stored = Vec::new();
        for task in &tasks {
            stored.push(db.load_torrent_file_bytes(&task.task_id).await.unwrap());
        }
        actor.shutdown().await.unwrap();
        assert_eq!(actor_task.await.unwrap().errors, Vec::<String>::new());
        server.abort();
        drop(service);
        db.close().await;
        tokio::fs::remove_dir_all(&dir).await.unwrap();

        for (path, response) in rejections {
            let RpcResponse::Failure(failure) = response else {
                panic!("{path} must be rejected: {response:?}");
            };
            let data = failure.error.data.unwrap();
            assert_eq!(data.code, ApplicationErrorCode::InvalidArgument, "{path}");
            assert_eq!(data.field.as_deref(), Some("url"), "{path}");
        }
        assert!(tasks_after_rejections.is_empty());
        let RpcResponse::Success(created) = created else {
            panic!("torrent URL should create a BT task: {created:?}");
        };
        assert_eq!(tasks.len(), 1);
        assert_eq!(created.result["taskId"], tasks[0].task_id);
        assert_eq!(tasks[0].url, "torrent-file://local");
        assert_eq!(tasks[0].origin_url, format!("{base}/seed.torrent"));
        assert_eq!(stored, [Some(TORRENT.to_vec())]);
    }

    /// 取种请求没指定队列时用默认队列的 User-Agent；写错的单次代理在每个建任务入口都被拒绝，
    /// 源站收不到请求。
    #[cfg(feature = "bt")]
    #[tokio::test]
    async fn torrent_fetch_uses_the_default_queue_and_bad_task_proxies_are_rejected() {
        use std::sync::{Arc, Mutex};

        use axum::{Router, http::HeaderMap, routing::get};
        use fluxdown_engine::download_manager::{CreateGroupSpec, TorrentUrlFetch};
        use fluxdown_engine::{Engine, EngineConfig};

        let agents = Arc::new(Mutex::new(Vec::new()));
        let seen = agents.clone();
        let app = Router::new().route(
            "/a.torrent",
            get(move |headers: HeaderMap| async move {
                let agent = headers["user-agent"].to_str().unwrap().to_owned();
                seen.lock().unwrap().push(agent);
                "de"
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/a.torrent", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let dir =
            std::env::temp_dir().join(format!("fluxdown-torrent-queue-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let save_dir = dir.to_string_lossy().into_owned();
        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 32);
        let selections = crate::selection::DaemonSelection::new(events.clone());
        let engine = Engine::new(
            EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: save_dir.clone(),
                app_data_dir: save_dir.clone(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            Arc::new(crate::event_hub::DaemonEngineEventSink(events.clone())),
            Arc::new(selections.clone()),
        )
        .await
        .unwrap();
        let db = engine.db.clone();
        let (actor, actor_task) = super::spawn_actor(
            engine,
            selections,
            events,
            tokio_util::sync::CancellationToken::new(),
        );
        actor
            .execute(ActorOperation::CreateQueue {
                name: "preferred".to_owned(),
                speed_limit_kbps: 0,
                upload_limit_kbps: 0,
                max_concurrent: 1,
                default_save_dir: String::new(),
                default_segments: 0,
                default_user_agent: "queue-agent".to_owned(),
            })
            .await
            .unwrap();
        let queues = db.load_all_queues().await.unwrap();
        let queue = queues.iter().find(|queue| queue.name == "preferred");
        db.set_config("default_queue_id", &queue.unwrap().queue_id)
            .await
            .unwrap();
        let fetch = |proxy_url: &str| {
            actor.execute(ActorOperation::FetchTorrentUrl(TorrentUrlFetch {
                url: url.clone(),
                cookies: "session=1".to_owned(),
                proxy_url: proxy_url.to_owned(),
                ..Default::default()
            }))
        };
        let fetched = fetch("").await;
        let mut rejections = Vec::new();
        for bad in ["http://bad host:80", "socks5://:1080", "http://"] {
            let request: fluxdown_protocol::CreateTaskRequest =
                serde_json::from_value(serde_json::json!({ "url": url, "proxyUrl": bad })).unwrap();
            let items = serde_json::from_value(serde_json::json!([{ "url": url }])).unwrap();
            rejections.push(fetch(bad).await);
            rejections.push(
                actor
                    .execute(ActorOperation::CreateTasks {
                        batch_id: format!("batch {bad}"),
                        common: Box::new(request.clone()),
                        items,
                        category_route: None,
                    })
                    .await,
            );
            rejections.push(
                actor
                    .execute(ActorOperation::CreateTask(Box::new(super::NewTask::new(
                        request,
                        Vec::new(),
                    ))))
                    .await,
            );
            rejections.push(
                actor
                    .execute(ActorOperation::CreateGroup {
                        spec: Box::new(CreateGroupSpec {
                            source_url: url.clone(),
                            proxy_url: bad.to_owned(),
                            ..Default::default()
                        }),
                    })
                    .await,
            );
        }
        let tasks = db.load_all_tasks().await.unwrap();
        actor.shutdown().await.unwrap();
        assert_eq!(actor_task.await.unwrap().errors, Vec::<String>::new());
        server.abort();
        db.close().await;
        tokio::fs::remove_dir_all(&dir).await.unwrap();

        assert!(matches!(
            fetched,
            Ok(super::ActorResult::TorrentBytes(Ok(_)))
        ));
        for (index, rejection) in rejections.into_iter().enumerate() {
            assert!(
                matches!(
                    &rejection,
                    Err(super::ActorCallError::Operation(super::ActorError::InvalidArgument(code)))
                        if code == "invalid-proxy"
                ),
                "entry {index} accepted an unusable proxy"
            );
        }
        assert!(tasks.is_empty());
        assert_eq!(*agents.lock().unwrap(), ["queue-agent"]);
    }

    /// `daemon.task.delete`：文件删不掉时回报「任务已保留」而不是成功，任务记录与文件都在
    /// （#986：此前单任务删除吞掉清理失败，客户端误以为已删除）。
    #[tokio::test]
    async fn delete_task_reports_kept_task_when_files_cannot_be_removed() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_delete_kept_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        // 「文件」实为非空目录：remove_file 必然失败（非占用类错误）。
        tokio::fs::create_dir_all(dir.join("locked.bin"))
            .await
            .expect("create undeletable target");
        tokio::fs::write(dir.join("locked.bin").join("payload"), b"keep")
            .await
            .expect("write payload");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        engine
            .db
            .insert_task(
                "done",
                "https://example.invalid/locked.bin",
                "locked.bin",
                &dir_text,
                8,
                0,
                "",
                "",
                "",
                3,
            )
            .await
            .expect("insert task");

        let result = execute_operation(
            ActorOperation::DeleteTask {
                task_id: "done".to_owned(),
                delete_files: true,
            },
            &mut engine,
            &events,
        )
        .await;
        assert!(
            matches!(result, Err(ActorError::TaskFilesKept { in_use: false, .. })),
            "failed file removal must be reported as a kept task"
        );
        assert!(
            engine
                .db
                .load_task_by_id("done")
                .await
                .expect("load task")
                .is_some(),
            "task record is kept"
        );
        assert!(dir.join("locked.bin").join("payload").exists());

        // With all references selected, shared cleanup takes place after the
        // record transaction. A failed unlink must not claim either row survived.
        engine
            .db
            .insert_task(
                "duplicate",
                "https://example.invalid/duplicate.bin",
                "locked.bin",
                &dir_text,
                8,
                0,
                "",
                "",
                "",
                3,
            )
            .await
            .expect("insert duplicate");
        let result = execute_operation(
            ActorOperation::DeleteTasks {
                task_ids: vec!["done".to_owned(), "duplicate".to_owned()],
                delete_files: true,
            },
            &mut engine,
            &events,
        )
        .await;
        assert!(matches!(
            result,
            Err(ActorError::Operation(message)) if message.contains("2 task record(s) deleted")
        ));
        for id in ["done", "duplicate"] {
            assert!(engine.db.load_task_by_id(id).await.unwrap().is_none());
        }
        assert!(dir.join("locked.bin").join("payload").exists());

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor delete kept test directory removal failed: {error}");
        }
    }

    /// `daemon.task.setPiecePicking`：BT 任务按缺省字段做部分更新并落库；不存在 / 非 BT
    /// 任务映射为 `NotFound`，不改库。
    #[tokio::test]
    async fn set_task_piece_picking_updates_bt_tasks_only() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_piece_picking_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create piece picking test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let set = |task_id: &str, sequential: Option<bool>, first_last: Option<bool>| {
            ActorOperation::SetTaskPiecePicking {
                task_id: task_id.to_owned(),
                sequential,
                first_last_pieces_first: first_last,
            }
        };
        for (id, url) in [
            (
                "bt",
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
            ),
            ("http", "https://example.invalid/a.bin"),
        ] {
            engine
                .db
                .insert_task(id, url, "a.bin", &dir_text, 0, 0, "", "", "", 2)
                .await
                .expect("insert task");
        }
        let picking = |task: fluxdown_engine::model::TaskInfo| {
            (task.bt_sequential, task.bt_first_last_pieces_first)
        };

        execute_operation(set("bt", Some(true), None), &mut engine, &events)
            .await
            .expect("BT task accepts sequential");
        execute_operation(set("bt", None, Some(true)), &mut engine, &events)
            .await
            .expect("BT task accepts first and last pieces first");
        let bt = engine
            .db
            .load_task_by_id("bt")
            .await
            .expect("load bt")
            .expect("bt exists");
        assert_eq!(picking(bt), (true, true));

        for id in ["missing", "http"] {
            assert!(matches!(
                execute_operation(set(id, Some(true), Some(true)), &mut engine, &events).await,
                Err(ActorError::NotFound)
            ));
        }
        let http = engine
            .db
            .load_task_by_id("http")
            .await
            .expect("load http")
            .expect("http exists");
        assert_eq!(picking(http), (false, false), "non-BT task is untouched");

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor piece picking test directory removal failed: {error}");
        }
    }

    /// `daemon.task.setBtLimits`：BT 任务按缺省字段做部分更新并落库（上传限速与做种限制
    /// 共用一列）；不存在 / 非 BT 任务映射为 `NotFound`，不改库。
    #[tokio::test]
    async fn set_task_bt_limits_updates_bt_tasks_only() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_bt_limits_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create bt limits test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(crate::event_hub::DaemonEngineEventSink(events.clone())),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let set = |task_id: &str, download: Option<i64>, upload: Option<i64>| {
            ActorOperation::SetTaskBtLimits {
                task_id: task_id.to_owned(),
                download_limit_bps: download,
                upload_limit_bps: upload,
            }
        };
        for (id, url) in [
            (
                "bt",
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
            ),
            ("http", "https://example.invalid/a.bin"),
        ] {
            engine
                .db
                .insert_task(id, url, "a.bin", &dir_text, 0, 0, "", "", "", 2)
                .await
                .expect("insert task");
        }
        let limits = |task: fluxdown_engine::model::TaskInfo| {
            (task.bt_download_limit_bps, task.seed_upload_limit_bps)
        };

        engine.manager.send_tasks_snapshot().await;
        let mut subscriber = events.subscribe();
        for operation in [
            ActorOperation::SetTaskSegments {
                task_id: "http".into(),
                segments: 12,
            },
            ActorOperation::SetTaskProxy {
                task_id: "http".into(),
                proxy_url: " HTTP://proxy.example/ ".into(),
            },
            ActorOperation::SetTaskPiecePicking {
                task_id: "bt".into(),
                sequential: Some(true),
                first_last_pieces_first: None,
            },
            ActorOperation::SetTaskSuperSeeding {
                task_id: "bt".into(),
                enabled: true,
            },
        ] {
            assert!(
                execute_operation(operation, &mut engine, &events)
                    .await
                    .is_ok()
            );
        }
        for id in ["http", "bt", "bt"] {
            assert!(matches!(
                subscriber.try_recv().as_deref().map(|frame| &frame.event),
                Ok(fluxdown_protocol::ServiceEvent::Daemon(
                    fluxdown_protocol::DaemonEvent::TaskChanged(row)
                )) if row.task_id == id
            ));
        }
        assert!(subscriber.try_recv().is_err());
        events.inspect(|snapshot| {
            assert_eq!(
                snapshot.task("http").map(|row| row.proxy_url.as_str()),
                Some("http://proxy.example:8080")
            );
            assert!(
                snapshot
                    .task("bt")
                    .is_some_and(|row| row.bt_sequential && row.bt_super_seeding)
            );
        });

        execute_operation(set("bt", Some(512_000), None), &mut engine, &events)
            .await
            .expect("BT task accepts a download limit");
        execute_operation(set("bt", None, Some(64_000)), &mut engine, &events)
            .await
            .expect("BT task accepts an upload limit");
        let bt = engine
            .db
            .load_task_by_id("bt")
            .await
            .expect("load bt")
            .expect("bt exists");
        assert_eq!(limits(bt), (512_000, 64_000));
        for upload_limit in [0, 64_000] {
            assert!(matches!(
                subscriber.try_recv().as_deref().map(|frame| &frame.event),
                Ok(fluxdown_protocol::ServiceEvent::Daemon(
                    fluxdown_protocol::DaemonEvent::TaskChanged(row)
                )) if row.task_id == "bt" && row.bt_download_limit_bps == 512_000
                    && row.seed_upload_limit_bps == upload_limit
            ));
        }
        assert!(subscriber.try_recv().is_err());

        execute_operation(set("bt", Some(0), None), &mut engine, &events)
            .await
            .expect("zero lifts the download limit");
        let bt = engine
            .db
            .load_task_by_id("bt")
            .await
            .expect("load bt")
            .expect("bt exists");
        assert_eq!(limits(bt), (0, 64_000), "the upload limit is left alone");

        // 做种限制整组提交：保存后不推送的话，客户端改下一项时会把旧值带回来。
        execute_operation(
            ActorOperation::SetTaskSeedLimits {
                task_id: "bt".to_owned(),
                ratio_limit_milli: 2_500,
                post_ratio_limit_milli: -2,
                seed_time_limit_minutes: -2,
                inactive_time_limit_minutes: -2,
                upload_limit_bps: 64_000,
            },
            &mut engine,
            &events,
        )
        .await
        .expect("save seeding limits");
        let published = events.inspect(|snapshot| {
            let task = snapshot.tasks.iter().find(|task| task.task_id == "bt");
            task.map(|task| task.seed_ratio_limit_milli)
        });
        assert_eq!(published, Some(2_500));

        for id in ["missing", "http"] {
            assert!(matches!(
                execute_operation(set(id, Some(1024), Some(1024)), &mut engine, &events).await,
                Err(ActorError::NotFound)
            ));
        }
        let http = engine
            .db
            .load_task_by_id("http")
            .await
            .expect("load http")
            .expect("http exists");
        assert_eq!(limits(http), (0, 0), "non-BT task is untouched");

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor bt limits test directory removal failed: {error}");
        }
    }

    /// `daemon.task.verify`：已完成的 .torrent 任务按 DB 种子字节校验落盘文件并经回执给出
    /// 结论；改坏数据后报告损坏文件；非 BT / 不存在的任务分别映射为参数错误 / NotFound。
    #[cfg(feature = "bt")]
    #[tokio::test]
    async fn verify_task_reports_integrity_and_rejects_ineligible_tasks() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_verify_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create verify test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let (maintenance_tx, _maintenance_rx) = tokio::sync::mpsc::unbounded_channel();

        // 单文件种子 "hello.txt"，内容 "hello"，一个 piece（SHA1 = aaf4c61d…）。
        let mut torrent =
            b"d4:infod6:lengthi5e4:name9:hello.txt12:piece lengthi16384e6:pieces20:".to_vec();
        torrent.extend_from_slice(&[
            0xaa, 0xf4, 0xc6, 0x1d, 0xdc, 0xc5, 0xe8, 0xa2, 0xda, 0xbe, 0xde, 0x0f, 0x3b, 0x48,
            0x2c, 0xd9, 0xae, 0xa9, 0x43, 0x4d,
        ]);
        torrent.extend_from_slice(b"ee");
        for (id, url) in [
            ("bt", "torrent-file://hello.torrent"),
            ("http", "https://example.invalid/a.bin"),
        ] {
            engine
                .db
                .insert_task(id, url, "hello.txt", &dir_text, 1, 0, "", "", "", 3)
                .await
                .expect("insert task");
        }
        engine
            .db
            .save_torrent_file_bytes("bt", &torrent)
            .await
            .expect("save torrent bytes");
        tokio::fs::write(dir.join("hello.txt"), b"hello")
            .await
            .expect("write landed file");

        let mut verify = async |task_id: &str| {
            let (ack, response) = tokio::sync::oneshot::channel();
            super::dispatch_operation(
                ActorOperation::VerifyTask {
                    task_id: task_id.to_owned(),
                },
                ack,
                &mut engine,
                &events,
                &maintenance_tx,
            )
            .await;
            response.await.expect("verify acknowledged")
        };
        match verify("bt").await {
            Ok(super::ActorResult::TaskVerify(result)) => {
                assert_eq!(result.status, fluxdown_protocol::TaskVerifyStatus::Intact);
                assert_eq!((result.total_pieces, result.verified_pieces), (1, 1));
            }
            _ => panic!("intact data must verify"),
        }
        tokio::fs::write(dir.join("hello.txt"), b"jello")
            .await
            .expect("corrupt landed file");
        match verify("bt").await {
            Ok(super::ActorResult::TaskVerify(result)) => {
                assert_eq!(result.status, fluxdown_protocol::TaskVerifyStatus::Damaged);
                assert_eq!(result.damaged_files, vec!["hello.txt".to_owned()]);
            }
            _ => panic!("corrupted data must be reported"),
        }
        assert!(matches!(
            verify("http").await,
            Err(ActorError::InvalidArgument(_))
        ));
        assert!(matches!(verify("missing").await, Err(ActorError::NotFound)));

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor verify test directory removal failed: {error}");
        }
    }

    /// `daemon.task.moveStorage` 对非 BT 任务（这里是已完成的 eD2K ISO）走统一编辑的搬移：
    /// 文件挪到新目录、任务位置落库；目标已有同名文件返回 `Conflict` 且原文件不动。
    #[tokio::test]
    async fn move_storage_relocates_completed_non_bt_task() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_move_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create move test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let (maintenance_tx, mut maintenance_rx) = tokio::sync::mpsc::unbounded_channel();
        engine
            .db
            .insert_task(
                "ed2k",
                "ed2k://|file|disc.iso|7|0123456789abcdef0123456789abcdef|/",
                "disc.iso",
                &dir_text,
                1,
                0,
                "",
                "",
                "",
                3,
            )
            .await
            .expect("insert task");
        tokio::fs::write(dir.join("disc.iso"), b"payload")
            .await
            .expect("write landed file");

        let mut move_to = async |target: &std::path::Path| {
            let (ack, mut response) = tokio::sync::oneshot::channel();
            super::dispatch_operation(
                ActorOperation::MoveTaskStorage {
                    task_id: "ed2k".to_owned(),
                    save_dir: target.to_string_lossy().into_owned(),
                },
                ack,
                &mut engine,
                &events,
                &maintenance_tx,
            )
            .await;
            loop {
                tokio::select! {
                    result = &mut response => break result.expect("move acknowledged"),
                    Some(event) = maintenance_rx.recv() => {
                        super::commit_maintenance(event, &mut engine, &events, &maintenance_tx)
                            .await;
                    }
                }
            }
        };

        let occupied = dir.join("occupied");
        tokio::fs::create_dir_all(&occupied)
            .await
            .expect("create occupied dir");
        tokio::fs::write(occupied.join("disc.iso"), b"other")
            .await
            .expect("write conflicting file");
        assert!(matches!(
            move_to(&occupied).await,
            Err(ActorError::Conflict(_))
        ));
        assert_eq!(
            tokio::fs::read(dir.join("disc.iso"))
                .await
                .expect("source kept"),
            b"payload"
        );

        let target = dir.join("移动 硬盘");
        assert!(matches!(
            move_to(&target).await,
            Ok(super::ActorResult::Unit)
        ));
        assert_eq!(
            tokio::fs::read(target.join("disc.iso"))
                .await
                .expect("moved file"),
            b"payload"
        );
        assert!(
            !dir.join("disc.iso").exists(),
            "source removed after commit"
        );
        tokio::fs::remove_file(target.join("disc.iso"))
            .await
            .expect("simulate file removed after task completed");
        let next_target = dir.join("another destination");
        let result = move_to(&next_target).await;
        assert!(
            matches!(result, Err(ActorError::TaskStateConflict(message))
                if message.contains("Restore it to its original location")),
            "missing source should require restoring the file, not changing the destination"
        );
        assert!(!next_target.exists());

        let task = engine
            .db
            .load_task_by_id("ed2k")
            .await
            .expect("load task")
            .expect("task exists");
        assert_eq!(task.save_dir, target.to_string_lossy());
        assert_eq!(task.status, 3, "completed task stays completed");

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor move test directory removal failed: {error}");
        }
    }

    #[cfg(feature = "bt")]
    #[tokio::test]
    async fn torrent_share_dispatch_releases_actor_before_reading_metadata() {
        use futures_util::FutureExt;
        let dir = std::env::temp_dir().join(format!("fluxdown-share-{}", uuid::Uuid::new_v4()));
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir.to_string_lossy().into_owned(),
                app_data_dir: dir.to_string_lossy().into_owned(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .unwrap();
        let events = crate::event_hub::DaemonEventHub::new(Default::default(), 32);
        let (maintenance_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (ack, mut response) = tokio::sync::oneshot::channel();
        // On a current-thread runtime the worker cannot run until we yield.
        super::dispatch_operation(
            ActorOperation::TorrentShare {
                task_id: "missing".into(),
                include_torrent: true,
            },
            ack,
            &mut engine,
            &events,
            &maintenance_tx,
        )
        .now_or_never()
        .expect("dispatch must not wait for the worker");
        assert!(matches!(
            response.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            response.await.unwrap(),
            Err(super::ActorError::InvalidArgument(_))
        ));
        engine.manager.shutdown().await;
        engine.db.close().await;
        tokio::fs::remove_dir_all(dir).await.unwrap();
    }

    /// `daemon.task.hash`：已完成单文件任务经 off-actor 计算、maintenance 回流写回并返回
    /// `algo=hex`；未完成 / 目录产物 / 不存在分别映射为参数错误 / 参数错误 / NotFound；
    /// 计算期间被重新下载的结果不写回（TaskStateConflict），哈希记录随重新下载清空。
    #[tokio::test]
    async fn hash_task_records_digest_and_discards_results_of_restarted_tasks() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_hash_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(dir.join("folder"))
            .await
            .expect("create hash test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let (maintenance_tx, mut maintenance_rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::fs::write(dir.join("hello.txt"), b"hello")
            .await
            .expect("write landed file");
        for (id, name, status) in [
            ("done", "hello.txt", 3),
            ("again", "hello.txt", 3),
            ("paused", "hello.txt", 2),
            ("folder", "folder", 3),
        ] {
            engine
                .db
                .insert_task(
                    id,
                    "https://example.invalid/a",
                    name,
                    &dir_text,
                    1,
                    0,
                    "",
                    "",
                    "",
                    1,
                )
                .await
                .expect("insert task");
            engine
                .db
                .update_task_status(id, status, "")
                .await
                .expect("set status");
        }

        let sha256 = fluxdown_engine::file_hash::HashAlgorithm::Sha256;
        let (ack, response) = tokio::sync::oneshot::channel();
        super::dispatch_operation(
            ActorOperation::HashTask {
                task_id: "done".to_owned(),
                algorithm: sha256,
                expected_hex: None,
            },
            ack,
            &mut engine,
            &events,
            &maintenance_tx,
        )
        .await;
        let event = maintenance_rx
            .recv()
            .await
            .expect("hash result reflows to actor");
        super::commit_maintenance(event, &mut engine, &events, &maintenance_tx).await;
        let expected =
            "sha256=2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".to_owned();
        match response.await.expect("hash acknowledged") {
            Ok(super::ActorResult::TaskHash(result)) => {
                assert_eq!(result.file_hash, expected);
                assert_eq!(result.matches, None, "legacy requests only compute");
            }
            _ => panic!("completed single-file task must be hashed"),
        }
        let done = engine
            .db
            .load_task_by_id("done")
            .await
            .expect("load done")
            .expect("done exists");
        assert_eq!(done.file_hash, expected);

        // Matching the previous hash is not enough: explicit verification reads the file again.
        tokio::fs::write(dir.join("hello.txt"), b"world")
            .await
            .expect("replace landed bytes");
        let (ack, response) = tokio::sync::oneshot::channel();
        super::dispatch_operation(
            ActorOperation::HashTask {
                task_id: "done".to_owned(),
                algorithm: sha256,
                expected_hex: Some(expected.strip_prefix("sha256=").unwrap().to_uppercase()),
            },
            ack,
            &mut engine,
            &events,
            &maintenance_tx,
        )
        .await;
        let event = maintenance_rx.recv().await.expect("verification result");
        super::commit_maintenance(event, &mut engine, &events, &maintenance_tx).await;
        let Ok(super::ActorResult::TaskHash(result)) =
            response.await.expect("verification acknowledged")
        else {
            panic!("a mismatch is a successful verification");
        };
        assert_eq!(result.matches, Some(false));
        assert_eq!(
            result.file_hash,
            "sha256=486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7"
        );
        let verified = engine
            .db
            .load_task_by_id("done")
            .await
            .expect("load verified task")
            .expect("verified task exists");
        assert_eq!(verified.file_hash, result.file_hash);
        assert_eq!(verified.checksum, done.checksum);

        // 计算期间任务被重新下载：结果作废，不写回。
        let job = engine
            .manager
            .file_hash_future("again", sha256, None)
            .await
            .expect("eligible");
        engine
            .db
            .update_task_status("again", 1, "")
            .await
            .expect("restart");
        assert_eq!(
            engine.manager.commit_file_hash(job.await).await,
            Err(fluxdown_engine::file_hash::FileHashError::Stale)
        );
        // 已记录的哈希随重新下载清空。
        engine
            .db
            .update_task_status("done", 1, "")
            .await
            .expect("restart done");
        let restarted = engine
            .db
            .load_task_by_id("done")
            .await
            .expect("load restarted")
            .expect("restarted exists");
        assert_eq!(restarted.file_hash, "");

        // 同步拒绝（DB 判定）直接回执；目录产物在读盘线程里判定，经 maintenance 回流后回执。
        let mut reject = async |task_id: &str| {
            let (ack, mut response) = tokio::sync::oneshot::channel();
            super::dispatch_operation(
                ActorOperation::HashTask {
                    task_id: task_id.to_owned(),
                    algorithm: sha256,
                    expected_hex: None,
                },
                ack,
                &mut engine,
                &events,
                &maintenance_tx,
            )
            .await;
            tokio::select! {
                result = &mut response => result.expect("rejection acknowledged"),
                Some(event) = maintenance_rx.recv() => {
                    super::commit_maintenance(event, &mut engine, &events, &maintenance_tx).await;
                    response.await.expect("rejection acknowledged")
                }
            }
        };
        for id in ["paused", "folder", "again"] {
            assert!(
                matches!(reject(id).await, Err(ActorError::InvalidArgument(_))),
                "{id} is not eligible"
            );
        }
        assert!(matches!(reject("missing").await, Err(ActorError::NotFound)));

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("actor hash test directory removal failed: {error}");
        }
    }

    /// `daemon.task.createMany`：保存目录 / 队列只解析一次，逐项拒绝映射为带字段的
    /// `InvalidArgument`，其余项照常创建；同 `batchId` 重放返回首次结果且不再建任务。
    #[tokio::test]
    async fn create_many_maps_item_rejections_and_replays_idempotently() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_create_many_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir)
            .await
            .expect("create createMany test dir");
        let dir_text = dir.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let item = |url: &str, checksum: &str| fluxdown_protocol::CreateTaskItem {
            url: url.to_owned(),
            file_name: String::new(),
            name_hint: None,
            name_is_hint: false,
            checksum: checksum.to_owned(),
            hls_hint: false,
        };
        let operation = || ActorOperation::CreateTasks {
            batch_id: "batch-1".to_owned(),
            common: Box::new(
                serde_json::from_value(serde_json::json!({
                    "url": "",
                    "startPaused": true,
                    "saveDir": dir_text,
                }))
                .expect("common request"),
            ),
            items: vec![
                item("http://127.0.0.1:1/a.bin", ""),
                item("thunder://not-base64!!", ""),
                item("http://127.0.0.1:1/b.bin", "md5=zz"),
                item("http://127.0.0.1:1/c.bin", ""),
            ],
            category_route: None,
        };
        async fn run(
            engine: &mut fluxdown_engine::Engine,
            events: &crate::event_hub::DaemonEventHub,
            operation: ActorOperation,
        ) -> Vec<fluxdown_protocol::CreateTaskOutcome> {
            match execute_operation(operation, engine, events).await {
                Ok(super::ActorResult::CreatedMany(results)) => results,
                Ok(_) => panic!("unexpected actor result"),
                Err(error) => panic!("createMany failed: {error}"),
            }
        }

        let first = run(&mut engine, &events, operation()).await;
        assert_eq!(first.len(), 4);
        assert!(first[0].task_id.is_some() && first[0].error.is_none());
        assert!(first[3].task_id.is_some() && first[3].error.is_none());
        for (index, field) in [(1, "url"), (2, "checksum")] {
            let error = first[index].error.as_ref().expect("rejection error");
            assert!(first[index].task_id.is_none());
            assert_eq!(
                error.code,
                fluxdown_protocol::ApplicationErrorCode::InvalidArgument
            );
            assert!(!error.retryable);
            assert_eq!(error.field.as_deref(), Some(field));
        }
        let stored = engine.db.load_all_tasks().await.expect("load tasks");
        assert_eq!(stored.len(), 2);
        assert!(
            stored
                .iter()
                .all(|task| task.save_dir == dir_text && task.status == 2)
        );

        let replay = run(&mut engine, &events, operation()).await;
        assert_eq!(
            replay, first,
            "the replay returns the first results verbatim"
        );
        assert_eq!(
            engine.db.load_all_tasks().await.expect("load tasks").len(),
            2,
            "the replay creates nothing"
        );

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("createMany test directory removal failed: {error}");
        }
    }

    /// `daemon.task.createMany` 携带分类路由：按条目初始名命中分类的条目落进分类目录，
    /// 未命中的条目留在基准目录（`common.saveDir`）。
    #[tokio::test]
    async fn create_many_applies_category_route_per_item() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_daemon_create_many_route_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let base = dir.join("base");
        let images = dir.join("images");
        for path in [&base, &images] {
            tokio::fs::create_dir_all(path)
                .await
                .expect("create createMany route test dir");
        }
        let dir_text = dir.to_string_lossy().into_owned();
        let base_text = base.to_string_lossy().into_owned();
        let images_text = images.to_string_lossy().into_owned();
        let mut engine = fluxdown_engine::Engine::new(
            fluxdown_engine::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir_text.clone(),
                app_data_dir: dir_text.clone(),
                bt_config: fluxdown_engine::bt_config::BtConfig::default(),
                proxy_config: fluxdown_engine::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: None,
            },
            std::sync::Arc::new(fluxdown_engine::NoopSink),
            std::sync::Arc::new(fluxdown_engine::NoopSelection),
        )
        .await
        .expect("construct engine");
        let events =
            crate::event_hub::DaemonEventHub::new(fluxdown_protocol::DaemonSnapshot::default(), 32);
        let item = |url: &str| fluxdown_protocol::CreateTaskItem {
            url: url.to_owned(),
            file_name: String::new(),
            name_hint: None,
            name_is_hint: false,
            checksum: String::new(),
            hls_hint: false,
        };
        let operation = ActorOperation::CreateTasks {
            batch_id: "route-batch".to_owned(),
            common: Box::new(
                serde_json::from_value(serde_json::json!({
                    "url": "",
                    "startPaused": true,
                    "saveDir": base_text,
                }))
                .expect("common request"),
            ),
            items: vec![
                item("http://127.0.0.1:1/photo.jpg"),
                item("http://127.0.0.1:1/notes.txt"),
                fluxdown_protocol::CreateTaskItem {
                    url: "http://127.0.0.1:1/download?response-content-disposition=attachment%3B%20filename%3Da.zip".to_owned(),
                    file_name: "Invoice".to_owned(),
                    name_hint: Some("observed.jpg".to_owned()),
                    ..Default::default()
                },
            ],
            category_route: Some(fluxdown_protocol::CategoryRouteDto {
                rules: vec![fluxdown_protocol::CategoryRuleDto {
                    match_mode: "extension".to_owned(),
                    extensions: vec!["jpg".to_owned()],
                    regex_pattern: String::new(),
                    url_pattern: String::new(),
                    save_dir: images_text.clone(),
                }],
                other_dir: String::new(),
                ..Default::default()
            }),
        };
        let results = match execute_operation(operation, &mut engine, &events).await {
            Ok(super::ActorResult::CreatedMany(results)) => results,
            Ok(_) => panic!("unexpected actor result"),
            Err(error) => panic!("createMany failed: {error}"),
        };
        assert!(
            results
                .iter()
                .all(|r| r.task_id.is_some() && r.error.is_none())
        );
        let stored = engine.db.load_all_tasks().await.expect("load tasks");
        assert_eq!(stored.len(), 3);
        let save_dir_of = |url_tail: &str| {
            stored
                .iter()
                .find(|task| task.url.ends_with(url_tail))
                .map(|task| task.save_dir.clone())
        };
        assert_eq!(
            save_dir_of("photo.jpg").as_deref(),
            Some(images_text.as_str())
        );
        assert_eq!(
            save_dir_of("notes.txt").as_deref(),
            Some(base_text.as_str())
        );
        let invoice = stored
            .iter()
            .find(|task| task.url.contains("response-content-disposition="))
            .expect("Invoice task");
        assert_eq!(invoice.file_name, "Invoice.jpg");
        assert_eq!(invoice.save_dir, images_text);

        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await {
            eprintln!("createMany route test directory removal failed: {error}");
        }
    }

    #[test]
    fn log_limit_falls_back_to_catalog_default_for_missing_or_invalid_values() {
        let limit = |value: Option<&str>| {
            let config = value
                .map(|v| {
                    std::collections::HashMap::from([("log_max_size_mb".to_owned(), v.to_owned())])
                })
                .unwrap_or_default();
            super::log_limit_bytes(&config)
        };
        assert_eq!(limit(Some("64")), 64 * 1024 * 1024);
        assert_eq!(limit(Some(" 1024 ")), 1024 * 1024 * 1024);
        for fallback in [None, Some("0"), Some("1025"), Some("abc"), Some("-3")] {
            assert_eq!(limit(fallback), 10 * 1024 * 1024, "{fallback:?}");
        }
    }
}
