mod browser;
mod bt_session;
mod change_url;
mod create;
mod deletion;
mod egress;
mod file_hash;
mod file_state;
mod groups;
mod http_family;
mod meta_probe;
mod progress_reporter;
mod queues;
mod resolve;
mod retention;
mod rss;
mod run_control;
pub(crate) use run_control::SESSION_STOP_BUDGET;
mod seeding;
mod snapshot;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;

#[cfg(feature = "plugins")]
use crate::events::PluginRetryEvent;
use crate::file_exists::FileExistsBehavior;
use crate::net_failure::extract_http_status;
use crate::net_failure::is_retriable_error;
use crate::net_failure::requires_manual_resume;
use crate::path_guard::is_safe_file_name;
use crate::path_guard::task_target_path;
use crate::segment_advisor::DEFAULT_AUTO_MAX_CONNECTIONS;
pub use browser::BrowserDownloadStartSpec;
use browser::BrowserHostedTask;
pub use browser::OfflineRenewalOutcome;
use browser::is_browser_only_scheme;
use browser::recover_offline_audio;
pub use bt_session::BT_DISABLED_MESSAGE;
#[cfg(any(feature = "bt", test))]
use bt_session::resolve_bt_custom_name;
pub use change_url::CHANGE_URL_CHECKPOINT_ERROR;
pub use change_url::CHANGE_URL_CREDENTIAL_ORIGIN_ERROR;
use change_url::ReplayableRequest;
pub use create::BatchItemOutcome;
pub use create::CreateRejection;
pub use create::NewTaskSpec;
use create::PreparedTask;
pub use create::UNSUPPORTED_PROTOCOL_MESSAGE;
use create::file_name_claimed_by_others;
use create::file_owned_by_others;
pub use create::preflight_create;
pub use create::rejects_unsupported_protocol;
use create::task_url_protocol;
pub use deletion::BatchDeleteOutcome;
pub use deletion::DeleteTaskError;
use deletion::owns_main_partial;
#[cfg(feature = "bt")]
use deletion::wait_for_download_exit;
use egress::SiteUserAgentRules;
pub(crate) use egress::TaskEgress;
#[cfg(test)]
pub(crate) use egress::pick_auto_takeoff;
pub use file_hash::FileHashOutcome;
pub(crate) use file_state::recover_pending_file_clears;
pub use groups::CreateGroupSpec;
pub use groups::GroupCreation;
pub use groups::GroupItemSpec;
use http_family::ChecksumClaim;
use http_family::ChecksumPartial;
use http_family::HttpFamilyRun;
use http_family::checksum_partial_owned;
use http_family::checksum_temp_path;
use http_family::finish_checksum_claim;
use http_family::run_http_family_task;
use meta_probe::META_PROBE_CONCURRENCY;
pub use progress_reporter::progress_reporter;
use queues::ScheduleEdge;
#[cfg(feature = "plugins")]
use resolve::INTERCEPT_RETRY_LIMIT;
#[cfg(feature = "plugins")]
use resolve::PLUGIN_FAILURE_DIAGNOSTIC_DELAY;
#[cfg(feature = "plugins")]
use resolve::PendingResolve;
#[cfg(feature = "plugins")]
pub use resolve::ResolveKind;
#[cfg(feature = "plugins")]
pub use resolve::ResolveOutcome;
pub use resolve::ResolvePreviewOutcome;
#[cfg(feature = "plugins")]
use resolve::ResolvedEgress;
#[cfg(feature = "plugins")]
use resolve::apply_chosen_variant;
pub use rss::TorrentUrlFetch;
#[cfg(feature = "bt")]
use seeding::ReseedStart;
#[cfg(feature = "bt")]
use seeding::SeedRowTotals;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};

use reqwest::Client;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::bt_config::BtConfig;
#[cfg(feature = "bt")]
use crate::bt_downloader::{self, SharedBtSession};
use crate::db::Db;
use crate::downloader;
use crate::downloader::outcome::WorkerOutcome;
use crate::events::{EngineEvent, EventSink, TaskDirectoryUpdate};
use crate::http_exchange::ActiveRequestIdentity;
use crate::job::{DownloadParams, ProgressUpdate};
use crate::job::{FrameSource, ProgressSender};
use crate::logger::{log_info, log_warn};
use crate::model::{FileClearState, TaskInfo};
#[cfg(feature = "bt")]
use crate::model::{SEEDING_STATUS_ACTIVE, SEEDING_STATUS_QUEUED};
use crate::naming;
use crate::protocol_proxy::{DownloadProtocol, ProtocolProxies};
use crate::proxy_config::{ProxyConfig, ProxyMode};
use crate::selection::HostSelection;

mod boost;
mod browser_archive;
#[cfg(all(feature = "bt", feature = "plugins"))]
mod bt_archive;
#[cfg(feature = "bt")]
mod bt_rebuild;
mod bt_rules;
#[cfg(feature = "bt")]
mod bt_share;
#[cfg(feature = "bt")]
mod bt_storage_ops;
pub(crate) mod content_reuse;
pub mod drop_folder;
mod group_dirs;
mod launch;
pub mod net_probe;
mod queue_state;
mod receipts;
mod rename;
#[cfg(feature = "plugins")]
mod resolve_route;
mod retention_grace;
mod retry_state;
mod run_registry;
mod settle;
#[cfg(feature = "bt")]
mod startup_cleanup;
pub(crate) mod subscription_import;
mod task_limits;
mod task_properties;
pub use boost::BoostError;
pub use browser_archive::{BrowserArchiveJob, BrowserArchiveOutcome};
#[cfg(feature = "bt")]
pub(crate) use bt_rebuild::BtSessionReleased;
#[cfg(feature = "bt")]
pub use bt_storage_ops::{BtMoveJob, BtMoveOutcome, BtMoveStart};
use queue_state::QueueState;
use receipts::Receipts;
use retry_state::{AutoFailoverTarget, RetryState, auto_failover_target};
use run_registry::{NewRun, RunBusy, RunRegistry};
use settle::Uncommitted;
use task_limits::TaskLimits;
pub use task_properties::{
    SettledTaskEdit, TaskEditJob, TaskEditOutcome, TaskEditSession, TaskEditStep,
};
#[cfg(test)]
mod egress_tests;
#[cfg(test)]
mod import_tests;
#[cfg(test)]
mod scaling_tests;

/// Extract a human-readable message from a panic payload.
fn panic_message(panic_info: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = panic_info.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = panic_info.downcast_ref::<String>() {
        s.clone()
    } else {
        "internal panic".to_string()
    }
}

/// A panicked worker fails its task. The process-wide panic hook owns the root log event;
/// the fallback below covers engine consumers that did not initialize it.
fn worker_panicked(task_id: &str, panic_info: &Box<dyn std::any::Any + Send>) -> WorkerOutcome {
    let message = panic_message(panic_info);
    if !crate::logger::panic_hook_installed() {
        crate::log_error!("[download] PANIC in task {}: {}", task_id, message);
    }
    WorkerOutcome::failed(message)
}

const MAX_DOWNLOAD_FAILURE_REASON_BYTES: usize = 512;

fn download_failure_reason(message: &str) -> String {
    static LINKS: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
        std::sync::LazyLock::new(|| {
            regex::Regex::new(r#"(?i)(?:[a-z][a-z0-9+.-]*://|magnet:\?)[^\s<>"']+"#)
        });
    let links = match &*LINKS {
        Ok(links) => links,
        // Never log the original reason when link redaction is unavailable.
        Err(_) => return "failure reason withheld: link redaction unavailable".to_owned(),
    };
    // Redact before truncation. Download errors may embed signed links with
    // arbitrary parameter names, so do not keep any part of a matched link.
    let mut reason = crate::logger::sanitize_log_str(message);
    if let std::borrow::Cow::Owned(redacted) = links.replace_all(&reason, "[LINK REDACTED]") {
        reason = redacted;
    }
    let unsafe_char = |ch: char| {
        ch.is_control()
            || matches!(
                ch,
                '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
    };
    if reason.contains(unsafe_char) {
        reason = reason.replace(unsafe_char, " ");
    }
    if reason.len() > MAX_DOWNLOAD_FAILURE_REASON_BYTES {
        let mut end = MAX_DOWNLOAD_FAILURE_REASON_BYTES - '…'.len_utf8();
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        reason.truncate(end);
        reason.push('…');
    }
    reason
}

fn log_terminal_task_failure(task: &crate::model::TaskInfo, generation: u64, auto_retries: u32) {
    let transport_failure = crate::net_failure::tag_of(&task.error_message);
    let http_status = extract_http_status(&task.error_message);
    let protocol = if is_bt_url(&task.url) {
        "bt"
    } else if is_ed2k_url(&task.url) {
        "ed2k"
    } else {
        crate::url_kind::protocol_kind_for_source(&task.url, false, task.hls_hint).as_str()
    };
    tracing::error!(
        task_id = %task.task_id,
        protocol,
        auto_retries,
        downloaded_bytes = task.downloaded_bytes,
        generation,
        ?transport_failure,
        ?http_status,
        reason = %download_failure_reason(&task.error_message),
        "download failed"
    );
}

/// 没有运行登记可收尾时（解析失败、起跑被拒）直接落失败态；worker 的失败走 [`settle`]。
async fn persist_task_failure(task_id: &str, msg: String, db: &Db, progress_tx: &ProgressSender) {
    if let Err(db_error) = db.update_task_status(task_id, 4, &msg).await {
        crate::logger::report_error("download", "persist task error status", &db_error);
    }
    // 与 worker 失败同样带上库里的进度，界面不会跳回 0%。
    let (frame, _) = crate::downloader::outcome::WorkerOutcome::failed(msg)
        .into_frame(db, task_id)
        .await;
    if let Some(frame) = frame {
        crate::downloader::outcome::publish(progress_tx, *frame).await;
    }
}

// ---------------------------------------------------------------------------
// Auto-retry constants
// ---------------------------------------------------------------------------

/// 用户主动取消任务时写入 DB 的 error_message 字面量。
///
/// 取消复用了 error 状态码（status=4），与真实网络错误共用同一状态。
/// 自动重试守卫 `is_task_in_error` 依据此字面量把"取消"与"可重试错误"
/// 区分开，避免用户取消的任务被自动重试逻辑重新启动。
/// `cancel_task` 写入、`is_task_in_error` 读取，两处必须保持一致，
/// 故提取为具名常量。
const CANCELLED_ERROR_MESSAGE: &str = "cancelled";

/// 任务级自动重试最大次数的默认值。网络 stall、连接重置等瞬时错误触发后，
/// 自动延迟恢复下载，避免大文件下载中途停止需要用户手动操作。
///
/// 运行时值由用户在设置中配置（config 表 `max_auto_retries`，经
/// [`DownloadManager::set_max_auto_retries`] 注入）：
/// `-1` = 无限重试，`0` = 关闭自动重试，`1..=10` = 重试次数上限。
const DEFAULT_MAX_TASK_AUTO_RETRIES: i32 = 3;

/// 批量暂停对失败任务（status 4）的作用范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailedPause {
    /// 用户显式选中：任何失败任务都落为暂停。
    Any,
    /// 全部暂停 / 停止队列 / 组暂停：只撤销仍在等待自动重试的失败任务，
    /// 已终止的失败保留错误态。
    RetryPending,
}

/// 自动重试基础延迟（秒）的默认值。实际延迟 = base × attempt，即 5s / 10s / 15s 递增。
///
/// 运行时值由用户在设置中配置（config 表 `auto_retry_delay_secs`，经
/// [`DownloadManager::set_auto_retry_delay_secs`] 注入）。`0` 表示无延迟立即重试。
const DEFAULT_AUTO_RETRY_BASE_DELAY_SECS: u64 = 5;

/// 单次自动重试延迟的上限（秒）。
///
/// 实际延迟按 `base × attempt` 线性递增，在无限重试模式（`max == -1`）下
/// `attempt` 会一直累加，若不封顶会让退避无界增长（例如 base=5 时第 1000 次
/// 重试要等 5000s），与用户对"无限重试=持续尝试"的预期相悖。钳到 5 分钟，
/// 既保留递增退避避免对故障源猛冲，又保证无限模式下仍会稳定地持续尝试。
const MAX_AUTO_RETRY_DELAY_SECS: u64 = 300;

/// BT 会话仅因「暂停中的未完成任务」而保活时的空闲宽限。
///
/// 保留会话让暂停任务的恢复只是 unpause（零校验、秒级）；但会话存活意味着 DHT
/// 心跳、tracker 重连等定时器常驻，NAS 上会一直唤醒休眠的硬盘。暂停通常是
/// 「晚点再继续」，故给 15 分钟宽限：期间恢复仍保持秒级；超时后释放会话，
/// 恢复走既有重建路径（`ensure_bt_session` + add_torrent + fastresume）。
/// 宽限从会话「除暂停任务外再无保活来源」那一刻起算，任何 BT 活动都会重置。
#[cfg(feature = "bt")]
const BT_SESSION_PAUSED_IDLE_GRACE: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// 起跑时强制的单一路径：一次性备用链路，或插件解析钉定的出口（媒体直链常绑定解析时的
/// 出口 IP，下载必须走同一出口、不做多路径）。`label` 是起飞路由标签。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ForcedRoute {
    target: AutoFailoverTarget,
    label: &'static str,
}

impl ForcedRoute {
    fn failover(target: AutoFailoverTarget) -> Self {
        Self {
            target,
            label: target.failover_label(),
        }
    }
}

/// Determine if a URL is a magnet link.
fn is_magnet(url: &str) -> bool {
    crate::bt_config::is_magnet_url(url)
}

/// Determine if a URL is a torrent-file sentinel (task created from .torrent file).
fn is_torrent_file_url(url: &str) -> bool {
    url.starts_with("torrent-file://")
}

/// Determine if a URL represents any kind of BT download (magnet or .torrent file).
fn is_bt_url(url: &str) -> bool {
    is_magnet(url) || is_torrent_file_url(url)
}

/// Determine if a URL is an `ed2k://` link (case-insensitive prefix; no parsing).
///
/// 无 `ed2k` feature 时 `ed2k` 模块不存在，这里仍要能识别该协议，才能明确
/// 拒绝而不是把它当 HTTP 链接去请求。
fn is_ed2k_url(url: &str) -> bool {
    url.trim_start()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ed2k://"))
}

/// URL 去重比较前的归一化：只剥离 fragment（`#` 之后的部分）与首尾空白。
/// 下载链接的 fragment 极少携带语义（网页锚点惯例），刻意不处理 query——
/// 部分 CDN 签名 URL 用不同 query token 分发同一份内容，一并折叠会把两个
/// 真正不同的签名链接误判为重复。
fn normalize_url_for_dedup(url: &str) -> &str {
    url.split_once('#').map_or(url, |(head, _)| head).trim()
}

fn normalize_task_url_scheme(url: &mut str) {
    if let Some(end) = url.find("://") {
        url[..end].make_ascii_lowercase();
    }
}

async fn emit_directory_updates(db: &Db, sink: &dyn EventSink, updates: Vec<TaskDirectoryUpdate>) {
    // A full snapshot may already have read the old flag. Let it publish first;
    // snapshots that read after the commit already include the correction.
    let _order = db.lock_event_order().await;
    sink.emit(EngineEvent::TaskDirectoriesChanged(updates));
}

fn download_temp_path(save_dir: &str, name: &str) -> PathBuf {
    let mut path = Path::new(save_dir).join(name).into_os_string();
    path.push(crate::path_guard::TEMP_EXT);
    path.into()
}

async fn finish_worker_reservation(claim: Option<&ChecksumClaim>) {
    if let Some(claim) = claim
        && let Err(error) = finish_checksum_claim(claim, true).await
    {
        crate::logger::report_warning("download-manager", "retain partial identity", &error);
    }
}

/// 预订随下载 future（或还在执行的占名探测）释放，不按数据库路径猜测。
struct ReservedTempPath {
    set: Arc<Mutex<HashSet<PathBuf>>>,
    path: PathBuf,
}

impl ReservedTempPath {
    fn try_new(set: &Arc<Mutex<HashSet<PathBuf>>>, path: PathBuf) -> Option<Self> {
        if !lock_reserved(set).insert(path.clone()) {
            return None;
        }
        Some(Self {
            set: Arc::clone(set),
            path,
        })
    }
}

impl Drop for ReservedTempPath {
    fn drop(&mut self) {
        lock_reserved(&self.set).remove(&self.path);
    }
}

/// 取出文件名预订集合的快照（只读判定与选名探测用；锁内仅克隆）。
fn reserved_snapshot(set: &Mutex<HashSet<std::path::PathBuf>>) -> HashSet<std::path::PathBuf> {
    lock_reserved(set).clone()
}

/// 取出文件名预订集合的互斥锁；锁中毒时恢复内层数据继续（集合仅存
/// 路径，无跨条目不变式，中毒后继续使用是安全的）。
fn lock_reserved(
    set: &Mutex<HashSet<std::path::PathBuf>>,
) -> std::sync::MutexGuard<'_, HashSet<std::path::PathBuf>> {
    set.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartOrigin {
    New,
    Restored,
    RestartMissing,
}

/// 启动序幕所需的「文件已存在」上下文（spawn 时快照）。
#[derive(Clone, Copy)]
struct PreludeCtx {
    global: FileExistsBehavior,
    protocol: DownloadProtocol,
    // HTML snapshots and explicit FLV recordings never replace or adopt an existing file.
    dedup_only: bool,
    origin: StartOrigin,
}

/// 序幕的探测能否直接用下载器的完整探测代替 `meta_prober` 的裸 HEAD：仅限 fresh、
/// 非 hint、无音轨对的 HTTP(S) 任务——恰好是 `run_download` 会自己做单请求探测的那一类。
/// 非 GET（表单 POST 等）同样在此发出它唯一的一次提交，响应留作数据连接。FTP / HLS /
/// DASH / BT / ed2k 与 hint（探测会作废一次性 URL）仍走 `meta_prober` 或不探测。
fn prelude_shares_downloader_probe(params: &DownloadParams) -> bool {
    downloader::held_probe_applies(params)
}

/// [`TaskDone`] 的阶段。
pub(crate) enum TaskDonePhase {
    /// spawned task 已结束：释放槽位，按结果写终态并走完成收尾。
    Finished(WorkerOutcome),
    /// 终态写库失败后的重试到期。
    RetryCommit,
    /// 启动序幕要询问「文件已存在」：任务让出并发槽挂起（DB 状态保持 0），
    /// spawned task 仍在等待答复。宿主只需转交 [`DownloadManager::on_task_done`]。
    AwaitingDecision,
    /// 答复已到（Cancel 表示取消下载 → 任务暂停）：manager 持久化决定并把任务
    /// 重新排到队首作为全新起跑。
    DecisionReady(crate::selection::FileExistsChoice),
    /// Verified bytes found off-actor; serialize association with file operations.
    ReuseCandidate(Box<content_reuse::ReuseCandidate>),
    /// A metadata-only worker needs the actor to commit an explicit decision.
    #[cfg(feature = "bt")]
    BtRuleDecision(Box<bt_rules::Decision>),
    /// Off-actor BT archive recognition or storage move has produced a result.
    #[cfg(all(feature = "bt", feature = "plugins"))]
    BtArchiveWorkReady,
}

/// Notification sent from a spawned download task when it finishes (or parks).
pub(crate) struct TaskDone {
    pub task_id: String,
    /// Generation counter — must match `active_tokens` entry to allow cleanup.
    /// Prevents a stale TaskDone from an old spawn removing a newer token.
    pub generation: u64,
    /// 通知阶段；宿主只有 `Finished` 才算任务结束。
    pub phase: TaskDonePhase,
}

impl TaskDone {
    /// spawned task 结束通知。
    pub(crate) fn finished(task_id: String, generation: u64, outcome: WorkerOutcome) -> Self {
        Self {
            task_id,
            generation,
            phase: TaskDonePhase::Finished(outcome),
        }
    }

    /// 任务行已是终态、只等收尾的回执。
    #[cfg(test)]
    pub(crate) fn committed(task_id: String, generation: u64) -> Self {
        Self::finished(task_id, generation, WorkerOutcome::Committed(None))
    }
}

async fn send_task_done(done_tx: &mpsc::Sender<TaskDone>, done: TaskDone) -> bool {
    if done_tx.send(done).await.is_err() {
        // 接收方随 actor/预览生命周期退出，不再需要此一次性通知。
        tracing::debug!("download-manager notification receiver closed");
        return false;
    }
    true
}

/// 解析 `HH:MM` 为当日分钟数（0..1440）。非法输入返回 `None`。
fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// 任务/队列两级上传限速的合成核心（纯函数，B/s，0 = 不设 torrent 级限制）。
///
/// 优先级：任务级 > 队列级。任务级 `task_bps` > 0 直接生效；否则队列级
/// `queue_kbps` > 0 时折算 ×1024；`queue_kbps` 为 `None` 表示任务不属于
/// 任何已知队列。全局 `upload_limit_bytes` 是 librqbit 会话级的第二层
/// 限速，恒作为上限叠加，不在此参与计算。
#[cfg(feature = "bt")]
fn effective_upload_bps(task_bps: i64, queue_kbps: Option<i64>) -> u64 {
    if task_bps > 0 {
        return task_bps as u64;
    }
    (queue_kbps.unwrap_or(0).max(0) as u64) * 1024
}

/// 单项「准备」结果。
enum PrepareOutcome {
    Ready(Box<PreparedTask>),
    /// `dedup_same_url` 命中：返回已有活跃任务 ID，不创建。
    Deduped(String),
    Rejected(CreateRejection),
}

/// 创建事实的发布形态。
#[derive(Clone, Copy)]
enum CreationAnnounce {
    /// 单个创建：每个任务一条 [`EngineEvent::TaskChanged`]（建组/裂变抑制时不发）。
    Single,
    /// 批量创建：整批一条 [`EngineEvent::TasksChanged`]。
    Batch,
}

/// Information needed to start a queued task later.
struct QueuedTask {
    task_id: String,
    url: String,
    save_dir: String,
    file_name: String,
    segments: i32,
    is_resume: bool,
    cookies: String,
    /// HTTP Referer header value. Empty = do not send Referer.
    referrer: String,
    /// File size hint from the browser extension. 0 = no hint / use probe.
    hint_file_size: i64,
    hls_hint: bool,
    record_flv: bool,
    /// Raw .torrent file bytes (empty for magnet/HTTP/FTP tasks).
    torrent_file_bytes: Vec<u8>,
    /// Per-task proxy URL override (e.g. "socks5://user:pass@host:port").
    /// Empty = use global proxy setting.
    proxy_url: String,
    /// Per-task user-agent override. Empty = use global UA setting.
    user_agent: String,
    initial_captured_user_agent: bool,
    /// Named queue ID this task belongs to. Empty = default queue.
    queue_id: String,
    /// Checksum spec for post-download integrity verification.
    /// Format: "algo=hexhash". Empty = skip verification.
    checksum: String,
    /// Per-task HTTPS certificate policy. False = strict verification.
    ignore_tls_errors: bool,
    /// 浏览器扩展捕获的额外 HTTP 请求头（如 Authorization）。
    extra_headers: std::collections::HashMap<String, String>,
    /// Pre-selected file indices for BT downloads (from the new-download dialog).
    /// Non-empty = skip the BtFilesInfo dialog.
    #[cfg_attr(not(feature = "bt"), allow(dead_code))]
    selected_file_indices: Vec<i32>,
    /// 浏览器扩展捕获的原始 HTTP method（如 "POST"）。`None` 视为 "GET"。
    /// 配合 `body` 字段一起重建 form-POST 等触发的下载请求事务。
    method: Option<String>,
    /// 浏览器扩展捕获的原始请求体（仅非 GET 时有意义）。
    body: Option<crate::request_spec::CapturedRequestBody>,
    /// 音频轨 URL（离散音视频轨对下载）。`Some` 时 `url` 为视频轨、此为音频轨，
    /// 引擎分别下载后 mux 合并；`None` 为普通单 URL 下载。
    audio_url: Option<String>,
    /// 命中的 resolver 插件 ID（空 = 无插件）。始终存在（feature 关时恒空且不读取）。
    #[cfg_attr(not(feature = "plugins"), allow(dead_code))]
    resolver_plugin_id: String,
    /// 是否已完成惰性解析（off-actor resolve 回流后置 true，避免重复解析）。
    #[cfg_attr(not(feature = "plugins"), allow(dead_code))]
    resolved: bool,
    /// resolver 插件担保直链支持 Range（`rangeSupported: true`）：跳过 probe 的
    /// 同时按已验证 Range 规划多段，不落入配额型端点式的保守单流启动。
    range_supported: bool,
    /// 二段解析标识（透传给 [`crate::plugin::ResolveRequest::resolver_item`]）。
    /// 空 = 初段解析。始终存在（feature 关时恒空且不读取）。
    #[cfg_attr(not(feature = "plugins"), allow(dead_code))]
    resolver_item: String,
    /// 任务持久化的原始 URL（插件拦截上下文的 `sourceUrl`；resolver 改写前）。
    source_url: String,
    /// resolver 下发的请求补丁（`(插件 ID, 补丁)`），每次运行起跑前应用。
    resolver_patch: Option<(String, crate::intercept::RequestPatch)>,
}

/// 清单裂变（外部无 UI 入口自动展开，D6）自动启动的总大小阈值：Σsize 超过
/// 此值时全员（含母任务）静默转 paused，不自动占用带宽/磁盘。未知大小的
/// 条目按 0 计（保守放行，记录在案，见设计文档 §6.3/§7.8）。
#[cfg(feature = "plugins")]
const FISSION_AUTO_START_MAX_TOTAL_BYTES: i64 = 10 * 1024 * 1024 * 1024;

#[cfg(feature = "plugins")]
struct PendingFailureDiagnostic {
    generation: u64,
    warned: bool,
    /// 回调期间用户停了队列或全部暂停：迟到的重试请求作废，失败态保留。
    retry_revoked: bool,
    observer: JoinHandle<()>,
}

#[cfg(feature = "plugins")]
impl Drop for PendingFailureDiagnostic {
    fn drop(&mut self) {
        // The observer owns join handles, not the callbacks: aborting it
        // detaches those tasks, leaving their ability to request retries intact.
        self.observer.abort();
    }
}

#[cfg(feature = "plugins")]
fn log_pending_task_failure(task: &TaskInfo, generation: u64, trigger: &'static str) {
    tracing::warn!(
        task_id = %task.task_id,
        generation,
        trigger,
        reason = %download_failure_reason(&task.error_message),
        "download attempt failed; plugin retry decision pending"
    );
}

pub struct DownloadManager {
    db: Db,
    client: Client,
    /// Current proxy configuration — used to rebuild Client on config change.
    proxy_config: ProxyConfig,
    protocol_proxies: Arc<ProtocolProxies>,
    site_request_headers: Option<Arc<crate::site_request_headers::SiteRequestHeaders>>,
    /// 每个任务的运行世代、活跃与停止中状态，见 [`RunRegistry`]。
    runs: RunRegistry,
    progress_tx: ProgressSender,
    progress_rx: Option<mpsc::Receiver<ProgressUpdate>>,
    done_tx: mpsc::Sender<TaskDone>,
    pub(crate) receipts: Receipts,
    /// Maximum number of concurrent active HTTP/FTP downloads.  0 = unlimited.
    /// BT tasks are excluded from this limit because each BT download is
    /// inherently multi-peer concurrent and managed by the shared librqbit
    /// session (which has its own `concurrent_init_limit`).
    max_concurrent: usize,
    /// 等待起跑的任务、队列设置、排队顺序与占用边沿。
    queue: QueueState,
    /// 全局、队列、任务三级限速。
    limits: TaskLimits,
    /// 自动重试次数、定时器与备用链路。
    retry: RetryState,
    /// Shared BT session — lazily initialised on first BT download.
    /// All BT tasks share a single `librqbit::Session` (DHT, trackers,
    /// listening port, speed limits) to avoid per-task resource waste.
    /// Wrapped in `Arc` so spawned download tasks can cache handles.
    #[cfg(feature = "bt")]
    bt_session: Option<Arc<SharedBtSession>>,
    // A cached handle is published before the worker finishes applying its initial choice.
    #[cfg(feature = "bt")]
    bt_selection_ready: HashMap<String, (u64, Arc<AtomicBool>)>,
    /// 当前 BT 会话的出口标签（`bt:*`，见 [`crate::auto_proxy::route`]）与脱敏端点：
    /// 代理在建会话时定死，BT 任务起跑 / 恢复 / 续种时按它落「链路」标签。
    #[cfg(feature = "bt")]
    bt_session_route: (&'static str, String),
    /// BT 防吸血宿主：策略对象在会话创建时注入 librqbit，配置热更新不重建会话。
    #[cfg(feature = "bt")]
    bt_guard: Arc<crate::bt_guard::BtGuardHost>,
    /// 最近一次为「文件」页解析的种子布局（任务不在会话里时用）：`(task_id, 布局)`。
    /// 布局不随时间变化，轮询期间不必每次重读、重解析种子字节。
    #[cfg(feature = "bt")]
    bt_layout_cache: std::sync::Mutex<Option<(String, Arc<crate::bt_task_files::TorrentLayout>)>>,
    /// Default save directory used to initialise the BT session.
    default_save_dir: String,
    /// Application data directory (exe dir) for BT persistence files.
    #[cfg_attr(not(feature = "bt"), allow(dead_code))]
    app_data_dir: String,
    /// 解析后的引擎数据目录（组件 bin/ 探测用；由 `Engine::new` 注入）。
    data_dir: std::path::PathBuf,
    /// User-configurable BT settings (DHT, UPnP, ports, custom trackers).
    bt_config: BtConfig,
    /// Globally configured user-agent string. Empty = use the built-in downloader UA.
    global_user_agent: String,
    site_user_agent_rules: SiteUserAgentRules,
    /// Global default segment count from settings. 0 = defer to segment_advisor.
    global_default_segments: i32,
    /// Auto 模式最大连接数上限（config `auto_max_connections`）。
    /// <=0 = 不限（罕见，仅显式配置），默认 [`DEFAULT_AUTO_MAX_CONNECTIONS`]。
    auto_max_connections: i32,
    /// 下载完成后是否把文件修改时间设为服务器提供的原始时间（HTTP
    /// `Last-Modified` / FTP `MDTM`；config `use_server_time`，默认关闭）。
    use_server_time: bool,
    /// 文件已存在时的处理策略（config `file_exists_behavior`，默认
    /// `Rename` = 自动重命名）。`Overwrite`/`Skip` 都只在重名冲突**只**
    /// 来自磁盘上已存在的最终文件时才生效；`.fdownloading` 临时文件与
    /// 并发任务的预订名仍按编号改名，绝不覆盖在途产物。
    file_exists_behavior: FileExistsBehavior,
    /// 多 CDN 节点并发下载全局开关（config `cdn_multi_enabled`，默认关，
    /// 实验性）。任务级还需通过 §3.2 前置条件（https/无代理/Range 已验证/
    /// 域名未学习为单连接等）才会真正聚合。
    cdn_multi_enabled: bool,
    /// CDN 加速网络（config `cdn_crowd_enabled`，默认开）：直连 HTTPS 任务的
    /// 众包测速上报 + 云端推荐节点辅助聚合，见 [`crate::cdn::CdnTaskInput::crowd`]。
    cdn_crowd_enabled: bool,
    /// 单任务最多钉定的 CDN 节点数（config `cdn_max_nodes`，0..=8；
    /// **0 = 自动**：按文件大小与并发连接数推导，默认值；SYS 兜底节点
    /// 不计入）。
    cdn_max_nodes: i32,
    /// 多网卡聚合下载全局开关（config `multi_nic_enabled`，默认关）。任务级
    /// 还需直连（无代理、无 Auto 多路径）、支持分段，且规划器在本机找到通向
    /// 不同上游的额外网卡才会真正聚合，见 [`crate::multi_nic`]。
    multi_nic_enabled: bool,
    /// 终态写库失败、正在等待重试的任务；重新起跑即作废。
    uncommitted: HashMap<String, Uncommitted>,
    /// 改属性打断或撤下了恢复请求、改完要恢复的任务；其间被暂停即移除。值为它恢复后占用的
    /// 队列，只等着恢复做种的已完成任务为 `None`。
    edit_resumes: HashMap<String, Option<String>>,
    /// 已写进启动恢复名单的任务，见 [`Self::list_startup_resume`]。
    listed_resumes: HashSet<String>,
    /// 完成后仍在后台进行的清理，结束时信号触发。见 [`Self::spawn_after_commit`]。
    after_commits: HashMap<String, CancellationToken>,
    /// 启动清理删空暂存目录与同一任务的 BT worker 起跑互斥。
    #[cfg(feature = "bt")]
    stage_gate: startup_cleanup::StageGate,
    /// 停机时中止 BT 分类归档；会话重建不影响它。
    #[cfg(all(feature = "bt", feature = "plugins"))]
    archive_cancel: CancellationToken,
    /// 本进程已建过 BT 会话：只有第一次要等上一个进程放开端口。
    #[cfg(feature = "bt")]
    bt_session_opened: bool,
    scheduled_tasks: HashMap<String, i64>,
    edit_jobs: crate::task_jobs::TaskJobs,
    /// 定时调度的边沿触发账本：(queue_id, 是否启动边沿) → 最近处理日期。
    /// 保证每个定时边沿每天至多触发一次（手动启停后同一天不再重复触发）；
    /// 内存级，重启清零——重启后当天已越过的边沿会补触发一次（见
    /// `tick_queue_schedules` 的当日补触发语义）。
    schedule_fired: HashMap<ScheduleEdge, chrono::NaiveDate>,
    /// 是否已完成启动时的 reset_incomplete_tasks_to_paused 矫正。
    /// 该矫正仅需在第一次 load_and_send_all_tasks 时执行一次，
    /// 后续由 create_task / batch_create 触发时不得重复重置。
    startup_reset_done: bool,
    /// 批量建组/清单裂变期间为 true：抑制 create_task 的逐任务 TaskProgress
    /// 与 enqueue_persisted_task 的逐次全量队列位置广播，由批量操作尾部的
    /// 一次 TasksSnapshot + 一次 QueuePositionsChanged 统一覆盖。
    suppress_bulk_broadcasts: bool,
    /// 文件跟踪扫描是否正在进行（防重叠）。内存级；`Arc` 以便 detached 扫描
    /// task 与调用方共享同一标志。
    scanning: Arc<AtomicBool>,
    /// 任务的文件被删除/移动时是否自动删除任务记录（config
    /// `file_missing_action` == `"delete"`，默认 false = 仅标记 `file_missing`
    /// 并保留任务记录）。开启时文件跟踪扫描把新判定为丢失的 task_id 经
    /// `missing_cleanup_tx` 回流给宿主 actor 执行删除。
    missing_file_auto_delete: bool,
    /// 文件丢失自动清理回流通道发送端：detached 扫描把本轮新判定为丢失的
    /// task_id 批次投进来，actor loop 收到后调用 `delete_tasks_batch`。
    missing_cleanup_tx: mpsc::Sender<Vec<String>>,
    /// 文件丢失自动清理回流接收端（仅取一次，交给 actor loop）。
    missing_cleanup_rx: Option<mpsc::Receiver<Vec<String>>>,
    /// 空闲（无活跃/排队任务）时是否仍执行周期性文件跟踪扫描（config
    /// `idle_file_scan`，默认开启）。关闭后，完全空闲期跳过定时扫描，
    /// 避免不必要地唤醒 NAS/网络盘；窗口聚焦、手动重扫等主动触发路径
    /// 不受此项影响，恒会执行。
    idle_file_scan: bool,
    /// 已完成记录保留（config `completed_record_retention_days`）：
    /// `-1` = 下载成功后立刻只删记录，`0` = 永不，`1..=3650` = 天数。
    /// 由 [`DownloadManager::purge_expired_completed_records`] 在被动事件上顺带清理，
    /// 无独立定时器（空闲静默契约）。
    completed_record_retention_days: i32,
    /// 上次执行保留期清理的单调时刻，用于去抖（见 `RETENTION_PURGE_DEBOUNCE`）。
    last_retention_purge: Option<std::time::Instant>,
    /// 做种在 actor 外落入停止原因，或宽限到期时通知宿主再清一次。
    retention_purge_tx: mpsc::Sender<()>,
    /// 上述通知的接收端（仅取一次，交给 actor loop）。
    retention_purge_rx: Option<mpsc::Receiver<()>>,
    /// 刚完成 / 刚停止做种的任务在宽限内不删，让各端快照先看到最终状态。
    retention_grace: retention_grace::RetentionGrace,
    /// 宽限时长；测试缩短它。
    retention_grace_period: std::time::Duration,
    /// 已安排的宽限到期唤醒时刻，避免每次清理都多起一个等待任务。
    retention_wake_at: Option<std::time::Instant>,
    /// Boost 模式当前优先任务 ID。None = 无优先任务。变化时持久化到 config
    /// `boost_state`，重启后由 `resume_on_start` 处理（见 `boost.rs`）。
    priority_task_id: Option<String>,
    /// 因 Boost 模式自动暂停的任务 ID，按暂停/恢复优先级有序、去重。
    /// 取消 Boost 时这些任务按此顺序自动恢复。
    auto_paused_ids: Vec<String>,
    /// Process-local browser non-GET requests for resuming unfinished tasks.
    /// Removed on completion, deletion, or URL replacement; never persisted.
    replayable_requests: HashMap<String, ReplayableRequest>,
    /// 未完成任务的 HLS 会话 Cookie：有的站点只下发一次，暂停后继续仍要带上。
    /// 完成、删除或换源时清除，不落库。
    hls_sessions: HashMap<String, crate::request_spec::SessionCookies>,
    /// 浏览器代管下载（POST / blob: / data:）：浏览器用已收到的响应流/内存数据
    /// 落盘，引擎镜像进度并在落盘后原子移入保存目录（不二次提交请求）。
    browser_hosted_tasks: HashMap<String, BrowserHostedTask>,
    /// An unlink that timed out may still be running with the publication guard.
    pending_file_unlinks: HashMap<String, JoinHandle<()>>,
    /// 上次落库做种时长的时刻（单调时钟）。`account_seeding_tick` 据此判定兜底
    /// 落库是否到点，见 [`seed_times_persist_due`]。
    #[cfg(feature = "bt")]
    last_seed_time_persist: Mutex<std::time::Instant>,
    /// 活动做种者的任务行事实缓存，供 [`Self::tick_seeding_upload`] 高频发帧
    /// 而不读库；求值 tick 写库后整体刷新，采样时剔除已不在做种的项。
    #[cfg(feature = "bt")]
    seed_row_totals: Mutex<HashMap<String, SeedRowTotals>>,
    /// BT 会话进入「仅因暂停中的未完成任务而保活」空闲期的起点（内存级）。
    /// `None` = 不在该空闲期。超过 [`BT_SESSION_PAUSED_IDLE_GRACE`] 后释放会话，
    /// 见 [`decide_bt_session_release`]。
    #[cfg(feature = "bt")]
    bt_paused_idle_since: Option<std::time::Instant>,
    /// 因在途挂载推迟了释放会话：挂载结束不产生事件，由求值节拍补查一次。
    #[cfg(feature = "bt")]
    bt_release_deferred: bool,
    /// 会话重建进行中：旧会话在 actor 外关停，期间不启动 BT。
    #[cfg(feature = "bt")]
    bt_rebuild: Option<bt_rebuild::BtRebuild>,
    #[cfg(feature = "bt")]
    bt_released_tx: mpsc::UnboundedSender<BtSessionReleased>,
    #[cfg(feature = "bt")]
    bt_released_rx: Option<mpsc::UnboundedReceiver<BtSessionReleased>>,
    /// 已完成 BT 任务的在途完整性校验（删除任务 / 关停时取消）。
    #[cfg(feature = "bt")]
    integrity_checks: crate::task_jobs::TaskJobs,
    /// 在途的 BT 数据搬移（`daemon.task.moveStorage`）：搬移期间拒绝恢复 / 删除 / 改文件。
    #[cfg(feature = "bt")]
    bt_moves: crate::task_jobs::TaskJobs,
    /// 启动时转到后台的续搬结果，见 [`Self::finish_startup_move`]。
    #[cfg(feature = "bt")]
    startup_move_tx: mpsc::UnboundedSender<BtMoveOutcome>,
    #[cfg(feature = "bt")]
    startup_move_rx: Option<mpsc::UnboundedReceiver<BtMoveOutcome>>,
    #[cfg(all(feature = "bt", feature = "plugins"))]
    bt_archive_results: Arc<tokio::sync::Mutex<HashMap<String, bt_archive::WorkResult>>>,
    /// 在途文件哈希作业（按需与下载完成后自动；删除任务 / 关停时取消）。
    file_hash_jobs: crate::task_jobs::TaskJobs,
    /// 后台收拾上次没做完的改目录（含等待重试）。
    relocation_jobs: crate::task_jobs::TaskJobs,
    /// 下载完成后自动计算哈希所用算法（config `hash_after_download` /
    /// `hash_algorithm`）；`None` = 关闭。
    hash_after_download: Option<crate::file_hash::HashAlgorithm>,
    /// 文件哈希的并发闸门（自动与手动共用）：同时只读一个文件，批量完成或连续打开详情时
    /// 逐个读盘，不与下载争抢磁盘带宽。
    file_hash_gate: Arc<Semaphore>,
    /// 自动哈希结果回流发送端：结果由宿主 actor 经 [`Self::commit_file_hash`] 发布。
    file_hash_tx: mpsc::UnboundedSender<FileHashOutcome>,
    /// 自动哈希结果回流接收端（仅取一次，交给宿主 actor）。
    file_hash_rx: Option<mpsc::UnboundedReceiver<FileHashOutcome>>,
    /// 后台收拾完上次中断的搬移（任务 ID），见 [`Self::on_relocation_settled`]。
    relocation_tx: mpsc::UnboundedSender<String>,
    relocation_rx: Option<mpsc::UnboundedReceiver<String>>,
    /// System 代理模式下按系统代理指纹缓存的全局 client（见 `global_client`）。
    system_client: std::sync::Mutex<Option<(String, Client)>>,
    /// 后台元数据探测的并发闸门（见 [`META_PROBE_CONCURRENCY`]）。
    probe_gate: Arc<Semaphore>,
    /// 已发起且未结束的元数据探测数（含排闸门等待者）；「稍后下载」没有队列位置，
    /// 以此给批量导入的探测设窗口上限（见 [`META_PROBE_WINDOW`]）。
    probes_outstanding: Arc<AtomicUsize>,
    /// 当前正在下载（或排队准备启动）的任务已预订的临时文件路径集合。
    ///
    /// 用于解决 `dedup_filename` 的 TOCTOU 竞态：多个并发任务同时调用
    /// `dedup_filename` 时，都可能看到磁盘上同名文件不存在，进而选出相同
    /// 文件名并相互覆盖对方的 `.fdownloading` 临时文件，导致文件内容丢失。
    ///
    /// 各下载 worker 在启动序幕占名，退出时由 `ReservedTempPath` 释放。
    /// 锁内只更新预订集合，不做 I/O。
    reserved_temp_paths: Arc<Mutex<HashSet<std::path::PathBuf>>>,
    /// In-process claims for checksum tasks; a retained handle pins the identity
    /// of a partial after its worker releases the reservation.
    checksum_preludes: HashMap<String, ChecksumClaim>,
    /// 引擎事件接收端(进度/队列变化/分段拆分等)——由宿主注入。
    sink: Arc<dyn EventSink>,
    /// 需要宿主介入决策的选择接口(HLS 画质/BT 文件选择)——由宿主注入。
    selector: Arc<dyn HostSelection>,
    /// 对端数据源（社区加速）；`None` = 宿主未装配。
    peer_source: Option<Arc<dyn crate::peer_source::PeerSource>>,
    /// RSS 订阅子系统（轮询调度 + 条目状态机）。任务创建仍收敛在
    /// [`DownloadManager::create_task`]，`RssManager` 只产出建任务指令。
    pub rss: crate::rss::RssManager,
    /// None while a supervising agent is preparing the first local preference snapshot.
    pub rss_categories: Option<crate::category_route::CategoryRoute>,
    /// 任务事件 Webhook 推送（免费自托管）。`emit` 同步返回、网络 IO 自 spawn，
    /// 因此可以直接在生命周期点位上调用，不影响 actor。
    webhook: Arc<crate::webhook::WebhookDispatcher>,
    /// 进程启动恢复（`resume_on_start`）进行中：期间登记占用但不发 `queue.started`。
    restoring_on_start: bool,
    /// 插件管理器（Arc 共享）。`None` 直到 `install_plugin_manager` 注入。
    /// 仅 `plugins` feature 下存在；feature 关时无此字段、下载主链路零变化。
    #[cfg(feature = "plugins")]
    plugin_manager: Option<Arc<crate::plugin::PluginManager>>,
    /// 插件网络出口（与 `plugin_manager` 同时注入）：全局代理变更时随之重建。
    #[cfg(feature = "plugins")]
    plugin_bridge: Option<Arc<crate::plugin::bridge::EngineBridge>>,
    /// off-actor resolve 回流通道（worker → actor `on_resolve_ready`）。
    #[cfg(feature = "plugins")]
    resolve_tx: mpsc::UnboundedSender<ResolveOutcome>,
    #[cfg(feature = "plugins")]
    resolve_rx: Option<mpsc::UnboundedReceiver<ResolveOutcome>>,
    /// 插件 onError 命令式重试意图通道（bridge → actor `plugin_request_retry`）。
    #[cfg(feature = "plugins")]
    plugin_retry_tx: mpsc::UnboundedSender<PluginRetryEvent>,
    #[cfg(feature = "plugins")]
    plugin_retry_rx: Option<mpsc::UnboundedReceiver<PluginRetryEvent>>,
    #[cfg(feature = "plugins")]
    pending_failure_diagnostics: HashMap<String, PendingFailureDiagnostic>,
    /// resolve 等待中的任务（start 携 QueuedTask，resume 为标记）。
    #[cfg(feature = "plugins")]
    pending_resolve: HashMap<String, PendingResolve>,
    /// resume 侧再入的解析结果（on_resolve_ready → do_resume_task 传递，避免改签名）。
    #[cfg(feature = "plugins")]
    resume_applied: HashMap<String, crate::plugin::ResolveResult>,
    /// 插件解析刚成功的任务的出口（on_resolve_ready 写入、紧随其后的起跑消费）：下载以
    /// 源链接定出口，Auto 下钉定解析所用的那条路径。每次解析回流覆盖，绝不跨运行保留。
    #[cfg(feature = "plugins")]
    resolved_egress: HashMap<String, ResolvedEgress>,
}

/// Configuration parameters for [`DownloadManager::new`].
/// Grouping avoids the `clippy::too_many_arguments` limit and makes
/// call sites self-documenting.
pub struct DownloadManagerConfig {
    pub max_concurrent: usize,
    pub speed_limit_bps: u64,
    pub upload_limit_bps: u64,
    pub default_save_dir: String,
    pub app_data_dir: String,
    pub data_dir: std::path::PathBuf,
    pub bt_config: BtConfig,
    pub proxy_config: ProxyConfig,
    pub user_agent: String,
}

impl DownloadManager {
    /// 装配或撤下对端数据源；只影响之后起跑的任务。
    pub fn set_peer_source(&mut self, source: Option<Arc<dyn crate::peer_source::PeerSource>>) {
        self.peer_source = source;
    }

    pub fn new(
        mut db: Db,
        config: DownloadManagerConfig,
        sink: Arc<dyn EventSink>,
        selector: Arc<dyn HostSelection>,
    ) -> Result<Self, crate::error::DownloadError> {
        db.closing = CancellationToken::new();
        let DownloadManagerConfig {
            max_concurrent,
            speed_limit_bps,
            upload_limit_bps,
            default_save_dir,
            app_data_dir,
            data_dir,
            bt_config,
            proxy_config,
            user_agent,
        } = config;
        // 库里残留的非法 UA 不得让整个引擎起不来：回退内置默认 UA 并记日志。
        let user_agent = if user_agent.is_empty()
            || reqwest::header::HeaderValue::from_str(&user_agent).is_ok()
        {
            user_agent
        } else {
            log_info!(
                "[manager] invalid global_user_agent in config ({:?}), falling back to default",
                user_agent
            );
            String::new()
        };
        let client = crate::http_client::build_client(&proxy_config, &user_agent)?;
        let (tx, rx) = mpsc::channel(8192);
        // TaskDone 很小且每个下载 spawn 只发一次；actor 在批量删除/关停时同步
        // 等 JoinHandle，不会消费该通道，容量必须覆盖同时结束的活跃任务数
        // （BT 不受并发上限约束），否则 send 阻塞使 handle 永远不完成。
        let (done_tx, done_rx) = mpsc::channel(8192);
        let (missing_cleanup_tx, missing_cleanup_rx) = mpsc::channel(8);
        let (retention_purge_tx, retention_purge_rx) = mpsc::channel(8);
        let (file_hash_tx, file_hash_rx) = mpsc::unbounded_channel();
        let (relocation_tx, relocation_rx) = mpsc::unbounded_channel();
        #[cfg(feature = "bt")]
        let (bt_released_tx, bt_released_rx) = mpsc::unbounded_channel();
        #[cfg(feature = "bt")]
        let (startup_move_tx, startup_move_rx) = mpsc::unbounded_channel();
        #[cfg(feature = "plugins")]
        let (resolve_tx, resolve_rx) = mpsc::unbounded_channel();
        #[cfg(feature = "plugins")]
        let (plugin_retry_tx, plugin_retry_rx) = mpsc::unbounded_channel();
        // RSS 子系统与 manager 共享同一个 DB 池与事件出口（两者都只是句柄
        // 克隆，不额外开连接）。
        let (rss_db, rss_sink) = (db.clone(), sink.clone());
        db.subscriptions.initialize(&data_dir);
        let webhook = Arc::new(crate::webhook::WebhookDispatcher::new(&proxy_config));
        // 防吸血宿主：持有 guard、策略对象与事件泵（空闲时不占任何唤醒源）。
        #[cfg(feature = "bt")]
        let bt_guard = Arc::new(crate::bt_guard::BtGuardHost::new(
            Arc::new(crate::bt_guard::BtGuard::new(
                crate::bt_guard::BtGuardConfig::default(),
            )),
            db.clone(),
            sink.clone(),
            proxy_config.clone(),
        ));
        // 投递日志变化要能推给宿主，打开着的日志面板才会活着更新
        // （「模拟一次下载完成」按钮全靠这条推送给出反馈）。
        webhook.set_sink(sink.clone());
        Ok(Self {
            db,
            client,
            proxy_config,
            protocol_proxies: Arc::new(ProtocolProxies::default()),
            site_request_headers: None,
            runs: RunRegistry::default(),
            progress_tx: tx.into(),
            progress_rx: Some(rx),
            done_tx,
            receipts: Receipts::new(done_rx),
            max_concurrent,
            queue: QueueState::default(),
            limits: TaskLimits::new(speed_limit_bps, upload_limit_bps),
            retry: RetryState::new(),
            #[cfg(feature = "bt")]
            bt_session: None,
            #[cfg(feature = "bt")]
            bt_session_route: (crate::route::BT_DIRECT, "direct".to_owned()),
            #[cfg(feature = "bt")]
            bt_guard,
            #[cfg(feature = "bt")]
            bt_layout_cache: std::sync::Mutex::new(None),
            default_save_dir,
            app_data_dir,
            data_dir,
            bt_config: bt_config.effective(),
            global_user_agent: user_agent,
            site_user_agent_rules: None,
            global_default_segments: 0,
            auto_max_connections: DEFAULT_AUTO_MAX_CONNECTIONS,
            use_server_time: false,
            file_exists_behavior: FileExistsBehavior::Rename,
            cdn_multi_enabled: false,
            cdn_crowd_enabled: true,
            multi_nic_enabled: false,
            cdn_max_nodes: 0, // 0 = 自动档
            schedule_fired: HashMap::new(),
            startup_reset_done: false,
            suppress_bulk_broadcasts: false,
            scanning: Arc::new(AtomicBool::new(false)),
            missing_file_auto_delete: false,
            missing_cleanup_tx,
            missing_cleanup_rx: Some(missing_cleanup_rx),
            idle_file_scan: true,
            completed_record_retention_days: 0,
            last_retention_purge: None,
            retention_purge_tx,
            retention_purge_rx: Some(retention_purge_rx),
            retention_grace: retention_grace::RetentionGrace::default(),
            retention_grace_period: retention_grace::RETENTION_GRACE,
            retention_wake_at: None,
            priority_task_id: None,
            auto_paused_ids: Vec::new(),
            replayable_requests: HashMap::new(),
            hls_sessions: HashMap::new(),
            browser_hosted_tasks: HashMap::new(),
            pending_file_unlinks: HashMap::new(),
            reserved_temp_paths: Arc::new(Mutex::new(HashSet::new())),
            checksum_preludes: HashMap::new(),
            sink,
            selector,
            peer_source: None,
            rss: crate::rss::RssManager::new(rss_db, rss_sink),
            rss_categories: Some(crate::category_route::CategoryRoute::default()),
            #[cfg(feature = "bt")]
            bt_selection_ready: HashMap::new(),
            webhook,
            restoring_on_start: false,
            #[cfg(feature = "bt")]
            last_seed_time_persist: Mutex::new(std::time::Instant::now()),
            #[cfg(feature = "bt")]
            seed_row_totals: Mutex::new(HashMap::new()),
            #[cfg(feature = "bt")]
            bt_paused_idle_since: None,
            #[cfg(feature = "bt")]
            bt_release_deferred: false,
            #[cfg(feature = "bt")]
            bt_rebuild: None,
            #[cfg(feature = "bt")]
            bt_released_tx,
            #[cfg(feature = "bt")]
            bt_released_rx: Some(bt_released_rx),
            #[cfg(feature = "bt")]
            integrity_checks: crate::task_jobs::TaskJobs::default(),
            #[cfg(feature = "bt")]
            bt_moves: crate::task_jobs::TaskJobs::default(),
            #[cfg(feature = "bt")]
            startup_move_tx,
            #[cfg(feature = "bt")]
            startup_move_rx: Some(startup_move_rx),
            #[cfg(all(feature = "bt", feature = "plugins"))]
            bt_archive_results: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            file_hash_jobs: crate::task_jobs::TaskJobs::default(),
            relocation_jobs: crate::task_jobs::TaskJobs::default(),
            uncommitted: HashMap::new(),
            edit_resumes: HashMap::new(),
            listed_resumes: HashSet::new(),
            after_commits: HashMap::new(),
            #[cfg(feature = "bt")]
            stage_gate: Default::default(),
            #[cfg(all(feature = "bt", feature = "plugins"))]
            archive_cancel: CancellationToken::new(),
            #[cfg(feature = "bt")]
            bt_session_opened: false,
            scheduled_tasks: HashMap::new(),
            edit_jobs: crate::task_jobs::TaskJobs::default(),
            hash_after_download: None,
            file_hash_gate: Arc::new(Semaphore::new(1)),
            file_hash_tx,
            relocation_tx,
            relocation_rx: Some(relocation_rx),
            file_hash_rx: Some(file_hash_rx),
            system_client: std::sync::Mutex::new(None),
            probe_gate: Arc::new(Semaphore::new(META_PROBE_CONCURRENCY)),
            probes_outstanding: Arc::new(AtomicUsize::new(0)),
            #[cfg(feature = "plugins")]
            plugin_manager: None,
            #[cfg(feature = "plugins")]
            plugin_bridge: None,
            #[cfg(feature = "plugins")]
            resolve_tx,
            #[cfg(feature = "plugins")]
            resolve_rx: Some(resolve_rx),
            #[cfg(feature = "plugins")]
            plugin_retry_tx,
            #[cfg(feature = "plugins")]
            plugin_retry_rx: Some(plugin_retry_rx),
            #[cfg(feature = "plugins")]
            pending_failure_diagnostics: HashMap::new(),
            #[cfg(feature = "plugins")]
            pending_resolve: HashMap::new(),
            #[cfg(feature = "plugins")]
            resume_applied: HashMap::new(),
            #[cfg(feature = "plugins")]
            resolved_egress: HashMap::new(),
        })
    }

    pub(crate) fn take_progress_rx(&mut self) -> Option<mpsc::Receiver<ProgressUpdate>> {
        self.progress_rx.take()
    }

    /// 测试自行收取结束回执。
    #[cfg(test)]
    pub(crate) fn take_done_rx(&mut self) -> Option<mpsc::Receiver<TaskDone>> {
        self.receipts.rx.take()
    }

    /// Take the receiver for delayed auto-retry notifications.
    /// The actor loop should select on this to resume stalled tasks.
    pub(crate) fn take_retry_rx(&mut self) -> Option<mpsc::Receiver<String>> {
        self.retry.take_due_rx()
    }

    /// 排程一次重试（自动重试 / 备用链路 / 插件 `requestRetry` 共用），`delay` 后经
    /// [`Self::take_retry_rx`] 回流。集合大小变化时向宿主上报 `RetryPendingChanged`。
    fn retry_schedule(&mut self, task_id: &str, queue_id: String, delay: std::time::Duration) {
        self.retry.schedule(task_id, queue_id, delay);
        self.report_retry_pending();
    }

    /// 撤销任务的重试排程（重试已落地、手动暂停/恢复/删除抢先等）。
    fn retry_unschedule(&mut self, task_id: &str) {
        self.retry.cancel(task_id);
        self.report_retry_pending();
    }

    /// 「等待重试」集合大小与上次上报不同时发出 `RetryPendingChanged`。
    fn report_retry_pending(&mut self) {
        if let Some(count) = self.retry.take_pending_change() {
            self.sink.emit(EngineEvent::RetryPendingChanged { count });
        }
    }

    /// 任务的上一段经历作废（重下、换源、删除）：清掉限速器、重试次数与定时器、备用链路
    /// 和解析状态。任务不得在运行。
    fn forget(&mut self, task_id: &str) {
        self.release_limiter(task_id);
        self.uncommitted.remove(task_id);
        self.retry.forget(task_id);
        self.report_retry_pending();
        self.clear_pending_resolve(task_id);
    }

    // -----------------------------------------------------------------------
    // Configuration update methods (called from actor when SaveConfig arrives)
    // -----------------------------------------------------------------------

    /// Update max concurrent tasks limit.  Immediately drains the queue
    /// if the new limit allows more active tasks.
    pub async fn set_max_concurrent(&mut self, max: usize) {
        self.max_concurrent = max;
        #[cfg(feature = "plugins")]
        if let Some(pm) = &self.plugin_manager {
            pm.set_resolve_capacity(max);
        }
        // Try to start queued tasks if we now have capacity.
        self.drain_queue().await;
    }

    /// 更新最大自动重试次数。`-1` = 无限，`0` = 关闭，`1..=10` = 次数上限。
    /// 仅影响后续失败任务的重试判定，不回溯已耗尽计数的任务。
    pub fn set_max_auto_retries(&mut self, v: i32) {
        self.retry.set_max_retries(v);
    }

    /// 更新自动重试基础延迟（秒）。实际延迟 = base × attempt（递增）。
    pub fn set_auto_retry_delay_secs(&mut self, v: u64) {
        self.retry.set_base_delay_secs(v);
    }

    /// Update the default save directory.  This is used when initialising a
    /// new BT session and as the fallback for new tasks.  If the BT session
    /// is already running, it won't move — but new `add_torrent` calls use
    /// per-torrent `output_folder` overrides, so this primarily affects
    /// future session re-creation (e.g. after app restart).
    pub fn set_default_save_dir(&mut self, dir: String) {
        self.default_save_dir = dir;
    }

    /// Update the Auto-mode max connection cap (config `auto_max_connections`).
    /// <=0 = unlimited (advisor value used as-is).
    pub fn set_auto_max_connections(&mut self, v: i32) {
        self.auto_max_connections = v;
    }

    /// Update whether completed downloads adopt the server-provided
    /// `Last-Modified` timestamp as the file's modification time
    /// (config `use_server_time`). Takes effect for downloads started
    /// after the change; already-running downloads keep the value they
    /// were spawned with.
    pub fn set_use_server_time(&mut self, v: bool) {
        self.use_server_time = v;
    }

    /// Update the "when file exists" behavior (config `file_exists_behavior`).
    /// Takes effect for downloads started after the change; already-running
    /// downloads keep the value they were spawned with.
    pub fn set_file_exists_behavior(&mut self, v: FileExistsBehavior) {
        self.file_exists_behavior = v;
    }

    /// 当前生效的全局下载限速（B/s，0 = 不限）。
    #[must_use]
    pub const fn effective_download_limit_bps(&self) -> u64 {
        self.limits.download_bps()
    }

    /// 当前生效的全局 BT 上传限速（B/s，0 = 不限）。
    #[must_use]
    pub const fn effective_upload_limit_bps(&self) -> u64 {
        self.limits.upload_bps()
    }

    fn apply_effective_speed_limits(&mut self) {
        self.limits
            .apply(|queue_id| self.queue.speed_limit_kbps(queue_id));
        #[cfg(feature = "bt")]
        if let Some(bt) = &self.bt_session {
            bt.set_speed_limit(self.limits.download_bps());
            bt.set_upload_speed_limit(self.limits.upload_bps());
        }
    }

    /// Update global speed limit (bytes/sec).  Takes effect immediately on
    /// all active and future HTTP/FTP/BT downloads.  0 = unlimited.
    pub fn set_speed_limit(&mut self, bps: u64) {
        if self.limits.base_download_bps() != bps {
            // 只影响走全局限速的运行：BT 与独立限速的队列不变。
            self.db
                .speed_history_live()
                .limiter_policy_changed(|id, bound| {
                    self.runs.active(id).is_none_or(|run| {
                        run.is_bt
                            || self.queue.speed_limit_kbps(bound.unwrap_or(&run.queue_id)) <= 0
                    })
                });
        }
        self.limits.set_base_download(bps);
        self.apply_effective_speed_limits();
    }

    /// Update global BT upload speed limit (bytes/sec)，覆盖下载期上传与
    /// 做种。已创建的共享 BT 会话立即热生效；未创建时记住取值，供
    /// [`Self::ensure_bt_session`] 惰性创建会话时使用。0 = 不限。
    pub fn set_upload_speed_limit(&mut self, bps: u64) {
        self.limits.set_base_upload(bps);
        self.apply_effective_speed_limits();
    }

    /// 设置或清除纯内存临时限速上限（如游戏模式），不写入持久化配置。
    ///
    /// 传入 `None` 或 `Some(0)` 表示该方向不施加临时上限；热生效到所有在跑任务与 BT 会话。
    /// 返回下载方向的临时上限是否改变（含独立限速的队列）。
    pub fn set_throttle_override(
        &mut self,
        download_bps: Option<u64>,
        upload_bps: Option<u64>,
    ) -> bool {
        let changed = self.limits.set_throttle(download_bps, upload_bps);
        if changed {
            self.db.speed_history_live().policy_changed(|_| true);
        }
        self.apply_effective_speed_limits();
        changed
    }

    /// Installs device-local protocol routes. Running HTTP-family tasks keep their clients
    /// until the next start or resume. Returns whether the BT session must be rebuilt.
    pub fn set_protocol_proxies(&mut self, config: &HashMap<String, String>) -> bool {
        let routes = ProtocolProxies::from_config(config);
        let bt_changed =
            routes.raw(DownloadProtocol::Bt) != self.protocol_proxies.raw(DownloadProtocol::Bt);
        self.protocol_proxies = Arc::new(routes);
        bt_changed
    }

    /// 清空已学习的域名连接上限观察（内存 + 持久化）。
    /// 供用户在设置中手动重置——学习结果与服务器当前策略不符时的逃生门。
    pub fn clear_domain_conn_caps(&self) {
        crate::segment_coordinator::clear_domain_conn_caps(&self.db);
    }

    /// 登记新一轮并返回其世代。上一轮的 writer 还没退出时返回 `None`：停止中的挂上恢复
    /// 请求，由它的结束回执重新起跑。
    async fn begin_run(&mut self, task_id: &str, run: NewRun) -> Option<u64> {
        match self.runs.begin(task_id, run) {
            Ok(generation) => {
                self.uncommitted.remove(task_id);
                Some(generation)
            }
            Err(busy) => {
                log_info!("[manager] task {task_id} not started: previous run is {busy:?}");
                if busy == RunBusy::Stopping {
                    self.request_resume(task_id).await;
                }
                None
            }
        }
    }

    /// 采纳或正在为重下重新占名时，库中旧路径不归任务所有。读库失败也按不拥有处理。
    async fn has_unowned_existing_path(&self, task_id: &str) -> bool {
        match self.db.get_exists_decision(task_id).await {
            Ok(value) => crate::file_exists::ExistsDecision::from_db(&value).has_unowned_path(),
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load file-exists decision",
                    &error,
                );
                true
            }
        }
    }

    /// 全局 overwrite 策略对应的覆盖授权。
    fn global_overwrite_policy(&self) -> crate::file_exists::OverwritePolicy {
        if matches!(self.file_exists_behavior, FileExistsBehavior::Overwrite) {
            crate::file_exists::OverwritePolicy::Any
        } else {
            crate::file_exists::OverwritePolicy::Never
        }
    }

    /// A same-name partial on disk does not establish ownership. Only the task's
    /// persisted progress or protocol checkpoints allow resuming without a new name.
    async fn never_started(&self, task: &TaskInfo) -> Result<bool, crate::error::DbError> {
        if task.file_clear_state == FileClearState::RestartPending {
            return Ok(true);
        }
        if task.status == 3 || task.downloaded_bytes != 0 {
            return Ok(false);
        }
        Ok(!self.db.has_resume_checkpoint(&task.task_id).await?)
    }

    /// Whether we have a free slot for a new HTTP/FTP download.
    /// BT tasks are excluded from this count because they are managed by the
    /// shared librqbit session with its own concurrency controls; completed
    /// torrents that keep seeding are capped separately by
    /// `bt_config.seed_max_active` and never consume download slots.
    fn has_capacity(&self) -> bool {
        if self.max_concurrent == 0 {
            return true;
        }
        self.runs.occupancy(None) < self.max_concurrent
    }

    /// 计算 BT 任务生效的 torrent 级上传限速（B/s，0 = 不设）。
    ///
    /// 优先级：任务级 > 队列级 > 全局。任务级 `seed_upload_limit_bps` > 0
    /// 直接生效；否则所属队列的 `upload_limit_kbps` > 0 时折算 ×1024；
    /// 都未设置返回 0（不设 torrent 级限制）。全局 `upload_limit_bytes`
    /// 是 librqbit 会话级的第二层限速，恒作为上限叠加，不在此参与计算。
    /// 任务级改动热生效；队列级改动在下一次 add/re-add 时生效。
    #[cfg(feature = "bt")]
    fn effective_task_upload_bps(&self, task: &TaskInfo) -> u64 {
        effective_upload_bps(
            task.seed_upload_limit_bps,
            self.queue
                .settings
                .get(&task.queue_id)
                .map(|q| q.upload_limit_kbps),
        )
    }

    /// Remove a finished task from active_tokens (called by actor loop).
    /// Only removes the entry if the generation matches, preventing a stale
    /// `TaskDone` from an old spawn from accidentally removing a newer token.
    /// 收尾后兜底结束已离场优先任务的 Boost（见 `boost.rs`）。
    pub(crate) async fn on_task_done(&mut self, done: TaskDone) {
        let task_id = done.task_id.clone();
        self.handle_task_done(done).await;
        self.reconcile_priority().await;
        // 完成帧刚发出：本任务先进宽限，各端快照看到 status=3 之后才删（见
        // `retention_grace`）。立即模式不再等 10 分钟去抖，其余已到期的记录照常清。
        self.hold_retention_grace([task_id.as_str()]);
        let immediate = self.completed_record_retention_days < 0;
        self.purge_expired_completed_records(immediate).await;
    }

    /// Run a WAL checkpoint when all tasks are idle (no active downloads and
    /// nothing queued) so the WAL file doesn't linger and cause sporadic disk
    /// I/O in the background.
    async fn maybe_wal_checkpoint(&self) {
        if self.runs.is_idle()
            && self.queue.pending.is_empty()
            && let Err(e) = self.db.wal_checkpoint().await
        {
            log_info!("[manager] wal_checkpoint error: {e}");
        }
    }

    /// 周期性文件跟踪扫描是否应当在本次 tick 执行：`idle_file_scan`
    /// 开启时恒执行；关闭时仅在有任务活跃或排队等待时才执行（避免刚
    /// 完成/正在下载期间因扫描被跳过而漏判文件丢失）。只用于 headless
    /// 定时器这一条被动触发路径；启动预热、窗口聚焦、手动重扫 API 都
    /// 直接调用 [`Self::spawn_file_scan`]，不经此判定。
    pub fn should_run_idle_scan(&self) -> bool {
        self.idle_file_scan || self.has_pending_downloads()
    }

    /// 是否有正在下载或排队等待的任务。「只在完全空闲时做」的宿主维护（如 daemon 的
    /// 数据库连接池空闲收缩）据此判定。
    pub fn has_pending_downloads(&self) -> bool {
        !self.runs.is_idle() || !self.queue.pending.is_empty()
    }

    /// 宿主收到 `retention_purge` 通知后调用：做种在 actor 外落入停止原因，或宽限
    /// 到期。跳过去抖；保留期为 0 时什么都不做。
    pub async fn purge_requested_completed_records(&mut self) {
        self.purge_expired_completed_records(true).await;
    }

    /// 轨对任务段行的任务坐标偏移：`audio_url` 标记存在且视频轨产物已就位
    /// （最终文件存在、无 `.fdownloading` 临时文件）→ 段行属音频轨，偏移 =
    /// 视频轨文件大小；其余情况 0（视频轨段行本就从任务坐标 0 起）。
    async fn track_pair_segment_base(&self, task_id: &str) -> i64 {
        match self.db.load_audio_url(task_id).await {
            Ok(Some(audio)) if !audio.is_empty() => {}
            _ => return 0,
        }
        let Ok(Some(t)) = self.db.load_task_by_id(task_id).await else {
            return 0;
        };
        if t.file_name.is_empty() {
            return 0;
        }
        let dest = std::path::Path::new(&t.save_dir).join(&t.file_name);
        let temp = PathBuf::from(format!("{}{}", dest.display(), crate::path_guard::TEMP_EXT));
        if tokio::fs::try_exists(&temp).await.unwrap_or(false) {
            return 0;
        }
        tokio::fs::metadata(&dest)
            .await
            .map(|m| m.len() as i64)
            .unwrap_or(0)
    }

    /// 引擎数据库句柄（同 crate 内的只读查询用，如测速读取任务请求上下文）。
    pub(crate) fn database(&self) -> &Db {
        &self.db
    }

    /// Generation the daemon must see finish before committing a redownload.
    pub fn redownload_worker_generation(&self, task_id: &str) -> Option<u64> {
        self.runs
            .active(task_id)
            .map(|entry| entry.generation)
            .or_else(|| self.runs.stopping(task_id).map(|entry| entry.generation))
    }

    /// 正在等待自动重试（或备用链路重试）的失败任务。「全部暂停」/ 停止队列
    /// 必须把它们纳入作用对象，否则暂停后重试到点又把任务拉起来。
    pub fn retry_pending_task_ids(&self) -> Vec<String> {
        self.retry
            .scheduled()
            .map(|(task_id, _)| task_id.to_owned())
            .collect()
    }

    pub(crate) fn db(&self) -> &Db {
        &self.db
    }
}

impl Drop for DownloadManager {
    fn drop(&mut self) {
        // Cancel all active downloads without waiting for their workers.
        self.runs.shutdown();
        self.queue.pending.clear();
        #[cfg(feature = "bt")]
        self.integrity_checks.cancel_all();
        #[cfg(feature = "bt")]
        self.bt_moves.cancel_all();
        self.file_hash_jobs.cancel_all();
        self.relocation_jobs.cancel_all();

        // Shut down the BT session on a dedicated thread to avoid deadlock.
        // `SharedBtSession::shutdown()` calls `runtime.block_on()`, which
        // panics if called from within a tokio runtime context.  Spawning a
        // std thread guarantees we are outside any runtime.
        #[cfg(feature = "bt")]
        if let Some(bt) = self.bt_session.take() {
            std::thread::spawn(move || match Arc::try_unwrap(bt) {
                Ok(owned) => owned.shutdown(),
                Err(shared) => shared.shutdown(),
            });
            // Note: we intentionally don't join the thread — the BT runtime
            // shutdown is best-effort on app exit.  The OS will reclaim
            // resources if it doesn't finish in time.
        }
    }
}

impl DownloadManager {
    /// 用户显式重命名任务文件。返回稳定错误码（供前端映射 i18n）：
    /// `invalid-name` / `task-active` / `bt-unsupported` / `not-found` /
    /// `target-exists` / `edit-busy` / `file-clear-pending`，磁盘 rename 失败返回原始 IO 错误文本。
    ///
    /// 约束与行为：
    /// - 仅接受非活跃任务（活跃任务的写入路径持有旧名句柄，重命名会与
    ///   finalize/分段写竞争）；actor 单线程串行化保证本方法执行期间不会
    ///   有新的 start/resume 插入。
    /// - BT 任务不支持：其落盘名由 `bt_custom_name`/metadata 驱动，且可能是
    ///   目录（librqbit 持句柄期间目录 rename 必败），语义与单文件重命名不同。
    /// - 磁盘上同时迁移最终文件、未完成任务的 `.fdownloading` 临时文件，以及任务
    ///   已登记的音轨文件。均不存在时仅改 DB（未开始/文件丢失）。
    /// - 清理后保留的路径只改任务记录，不探测或移动磁盘文件。
    /// - 迁移文件时，目标名已被磁盘占用即拒绝，绝不覆盖既有文件。
    /// - 新名必须是 [`naming::sanitize_filename`] 的不动点：各下载器（HTTP / FTP /
    ///   HLS / DASH / eD2K）续传时都按清洗后的名字重建 `.fdownloading` 路径，
    ///   清洗会改写的名字（Windows 非法字符、保留设备名、首尾点 / 空格、超长）
    ///   改名后续传找不到临时文件，进度归零并遗留孤儿临时文件。
    pub async fn rename_task(&mut self, task_id: &str, new_name: &str) -> Result<(), String> {
        if self.edit_jobs.is_running(task_id) {
            return Err("edit-busy".into());
        }
        let new_name = new_name.trim();
        if !is_safe_file_name(new_name) {
            return Err("invalid-name".to_string());
        }
        // 停止中的 worker 仍按旧名写入；暂停直播录制时还会按旧名定稿。
        if self.runs.is_active(task_id)
            || self.runs.is_stopping(task_id)
            || self.uncommitted.contains_key(task_id)
        {
            return Err("task-active".to_string());
        }
        let t = match self.db.load_task_by_id(task_id).await {
            Ok(Some(t)) => t,
            Ok(None) => return Err("not-found".to_string()),
            Err(e) => return Err(format!("db: {e}")),
        };
        // status 1/5 而不在 active_tasks 属异常残留，同样拒绝。
        if t.status == 1 || t.status == 5 {
            return Err("task-active".to_string());
        }
        if is_bt_url(&t.url) {
            return Err("bt-unsupported".to_string());
        }
        if t.file_name == new_name {
            return Ok(());
        }
        if (t.status != 3
            && (t.record_flv
                || deletion::RecordingPartial::blocks_move(
                    &self
                        .db
                        .load_cleanup_task(task_id)
                        .await
                        .map_err(|e| format!("db: {e:#}"))?
                        .ok_or("not-found")?,
                )))
            || self
                .db
                .recording_journal(task_id)
                .await
                .map_err(|e| e.to_string())?
                .is_some()
            || self.relocation_pending(task_id).await
        {
            return Err("edit-busy".into());
        }
        self.rename_stopped_task(t, new_name).await
    }

    /// [`Self::rename_task`] 的执行部分：调用方已确认没有 worker 在写这个任务的文件。
    async fn rename_stopped_task(&mut self, t: TaskInfo, new_name: &str) -> Result<(), String> {
        let task_id = t.task_id.clone();
        let task_id = task_id.as_str();
        self.check_file_clear_path_edit(&t)?;
        recover_offline_audio(&self.db, task_id)
            .await
            .map_err(|e| e.to_string())?;
        if t.status == 3
            && !t.file_clear_state.retains_path_only()
            && (self.has_unowned_existing_path(task_id).await
                || file_owned_by_others(&self.db, &t.save_dir, &t.file_name, &[task_id.to_owned()])
                    .await)
        {
            return Err("shared-source-file".into());
        }
        // 名字未变时上面已直接放行：`out=` 等入口落库的未清洗原名（起跑前尚未被下载器改写）
        // 原样确认不应报错。
        if naming::sanitize_filename(new_name) != new_name {
            return Err("invalid-name".to_string());
        }
        let mut t = t;
        t.properties.name_explicit = true;
        if t.file_clear_state.retains_path_only() {
            self.db
                .rename_task_outputs(&t, new_name, &[], None)
                .await
                .map_err(|error| format!("db: {error}"))?;
        } else {
            self.rename_task_files(&t, new_name).await?;
        }
        // 名字由用户改定：此前的逐任务「文件已存在」决定绑定的是旧名，作废。
        if let Err(error) = self.db.set_exists_decision(task_id, "").await {
            crate::logger::report_error("download-manager", "clear file-exists decision", &error);
        }
        log_info!(
            "[manager] rename_task {}: '{}' -> '{}'",
            task_id,
            t.file_name,
            new_name
        );
        // 排队项自带起跑时用的名字，不同步就会按旧名下载并把旧名写回库。
        if let Some(queued) = self.queue.pending.get_mut(task_id) {
            new_name.clone_into(&mut queued.file_name);
        }
        self.send_tasks_snapshot().await;
        Ok(())
    }

    async fn registered_audio_moves(
        &self,
        task: &TaskInfo,
        new_dir: &Path,
        new_name: &str,
    ) -> Result<[Option<(PathBuf, PathBuf)>; 2], String> {
        let owned = self
            .db
            .load_cleanup_task(&task.task_id)
            .await
            .map_err(|e| format!("db: {e:#}"))?
            .ok_or("not-found")?;
        let rename = task.file_name != new_name;
        let mut audio = owned.audio_output_name;
        if rename && audio.is_empty() && !task.file_name.is_empty() {
            // Older downloads may have registered the canonical companion only as an artifact.
            let legacy = crate::output::build_audio_path(Path::new(&task.file_name));
            let name =
                crate::path_guard::file_name(&legacy).map_err(|_| "invalid-artifact-name")?;
            if self
                .db
                .has_task_artifact(&task.task_id, name)
                .await
                .map_err(|e| format!("db: {e:#}"))?
            {
                audio = name.to_owned();
            }
        }
        let partial = owned.audio_partial_name;
        let old_dir = Path::new(&task.save_dir);
        let audio = is_safe_file_name(&audio).then_some(audio);
        let partial = is_safe_file_name(&partial).then_some(partial);
        let mut renamed_audio = (rename && (audio.is_some() || partial.is_some()))
            .then(|| crate::output::build_audio_path(&new_dir.join(new_name)));
        let renamed_partial = partial.as_ref().and_then(|_| {
            let path = if audio.is_some() {
                renamed_audio.clone()
            } else {
                renamed_audio.take()
            }?;
            let mut path = path.into_os_string();
            path.push(crate::path_guard::TEMP_EXT);
            Some(PathBuf::from(path))
        });
        let pair = |name: String, target: Option<PathBuf>| {
            let source = old_dir.join(&name);
            (source, target.unwrap_or_else(|| new_dir.join(name)))
        };
        Ok([
            audio.map(|name| pair(name, renamed_audio)),
            partial.map(|name| pair(name, renamed_partial)),
        ])
    }

    async fn check_rename_destination(
        old: &Path,
        new: &Path,
        source_present: bool,
    ) -> Result<bool, String> {
        async fn is_case_alias(
            old: &Path,
            new: &Path,
            target: &std::fs::Metadata,
        ) -> std::io::Result<bool> {
            let (Some(dir), Some(old_name), Some(new_name)) =
                (old.parent(), old.file_name(), new.file_name())
            else {
                return Ok(false);
            };
            let folded = new_name.to_string_lossy().to_lowercase();
            if new.parent() != Some(dir) || old_name.to_string_lossy().to_lowercase() != folded {
                return Ok(false);
            }

            #[cfg(not(unix))]
            let _ = target;
            #[cfg(unix)]
            let same_file = {
                use std::os::unix::fs::MetadataExt as _;
                let source = tokio::fs::symlink_metadata(old).await?;
                (source.dev(), source.ino()) == (target.dev(), target.ino())
            };
            #[cfg(windows)]
            let same_file = {
                use std::os::windows::fs::OpenOptionsExt as _;
                use windows_sys::Win32::Storage::FileSystem::{
                    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
                };
                let (old, new) = (old.to_owned(), new.to_owned());
                tokio::task::spawn_blocking(move || {
                    let mut options = std::fs::OpenOptions::new();
                    options
                        .access_mode(0)
                        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
                    crate::file_hash::same_file(&options.open(old)?, &options.open(new)?)
                })
                .await??
            };
            #[cfg(not(any(unix, windows)))]
            let same_file = false;
            if !same_file {
                return Ok(false);
            }

            // Identity alone would also accept two hard links. A true case alias
            // has only one directory entry for the two spellings.
            let mut entries = tokio::fs::read_dir(dir).await?;
            let mut found = false;
            while let Some(entry) = entries.next_entry().await? {
                if entry.file_name().to_string_lossy().to_lowercase() == folded {
                    if found {
                        return Ok(false);
                    }
                    found = true;
                }
            }
            Ok(found)
        }

        match tokio::fs::symlink_metadata(new).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(format!("rename: {error}")),
            Ok(target)
                if source_present
                    && is_case_alias(old, new, &target)
                        .await
                        .map_err(|error| format!("rename: {error}"))? =>
            {
                Ok(true)
            }
            Ok(_) => Err("target-exists".into()),
        }
    }

    /// Replace the default request headers captured by future download runs and probes.
    pub fn set_site_request_headers(
        &mut self,
        rules: crate::site_request_headers::SiteRequestHeaders,
    ) {
        self.site_request_headers = (!rules.is_empty()).then(|| Arc::new(rules));
    }
}

#[cfg(test)]
mod file_exists_tests;
