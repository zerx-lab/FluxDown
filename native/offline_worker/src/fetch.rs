//! 取源任务（`mode = "fetch"`）：按来源类型走两条有界窗口中转，共用同一份节点磁盘账本（[`crate::ledger`]）。
//!
//! - **HTTP / HTTPS**：[`crate::relay`]，worker 自己按片发请求取源。
//! - **BT（种子 / 磁力）**：[`crate::bt_relay`]，经节点共享的 BT 会话按 piece 取数，按文件分片凑齐即上传。
//!
//! 两条路径都是边下边传边删：本地盘只放「已下载、还没传完」的窗口，分片（每个文件的分片大小见
//! [`crate::parts::part_bytes`]，租约里的 `partBytes` 优先）传完即删、归还预留，ETag 与 PUT 耗时 / 失败次数经
//! `progress.parts` 成批回报。
//!
//! 租约里已在服务端落定的文件（`done`）不下载、不上传，也不进 `complete`；全部文件都已落定（或每个分片服务端
//! 都已有）时不取源，直接收尾。收尾的 `complete` 只带 `{idx, size}`：内容哈希由服务端从对象存储读回后权威计算，
//! 节点不上报任何哈希。
//!
//! 每个租约任务一个独占目录，`complete` / `fail` / 取消 / 租约丢失后整目录删除，之后才归还账本预留。运行中剩余
//! 物理空间低于 [`DISK_FLOOR`] 同样失败（账本只管本进程的预留，管不到别的进程占的盘）。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio_util::sync::CancellationToken;

use crate::api::{ApiError, NodeClient};
use crate::bt_relay::{BtHost, BtInput};
use crate::content_match::Directives;
use crate::http_source::{NetClass, SEGMENTED_UNSUPPORTED, classify_text, is_segmented_url};
use crate::ledger::{DiskLedger, Reservation, ReserveError};
use crate::parts;
use crate::socks::SocksEgress;
use crate::source::FileLayout;
use crate::uploader::Uploader;
use crate::wire::{
    CompleteFile, CompleteRequest, Empty, FailRequest, LeasedFile, LeasedTask, PartEntry,
    ProgressRequest, ProgressResponse, SourceKind,
};

pub(crate) const TICK: Duration = Duration::from_millis(500);
const PROGRESS_EVERY: Duration = Duration::from_secs(10);
const PROGRESS_RETRY: Duration = Duration::from_secs(5);
const EARLY_REPORT_GAP: Duration = Duration::from_secs(2);
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_PENDING_PARTS: usize = 8;
const MAX_TORRENT_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const DISK_CHECK_EVERY_TICKS: u32 = 20;
/// 文件清单登记请求体上限：与 FluxCloud 节点 API 的 4 MiB 上限（`MAX_NODE_BODY_BYTES`）对齐，留 4 KiB 余量。
pub(crate) const MAX_REGISTER_BODY_BYTES: usize = 4 * 1024 * 1024 - 4 * 1024;
/// 节点磁盘账本的容量 = 启动时 `tasks_dir` 所在盘的可用空间减去这个保留量：留给系统、日志与引擎自身的开销。
pub const DISK_RESERVE: u64 = 2 * 1024 * 1024 * 1024;
/// 运行中物理剩余空间的下限。
pub const DISK_FLOOR: u64 = 256 * 1024 * 1024;
/// 任务「只在等节点磁盘账本」（没有取到字节、没有分片完成、没有上传、也没有读 / 跳过来源）的最长时间：
/// 超过就以可重试的 `disk_busy` 放弃租约，让别的节点接手，免得被账本里一个慢任务无限期占住租约和名额。
pub(crate) const LEDGER_WAIT_MAX: Duration = Duration::from_secs(10 * 60);
/// 收尾前强制回报进度的重试次数。
const FLUSH_ATTEMPTS: u32 = 4;

/// 一个租约任务运行所需的共享句柄。
#[derive(Clone)]
pub struct TaskEnv {
    pub client: Arc<NodeClient>,
    /// 节点共享的 BT 会话（BT 来源与 BT 探测用，第一次用到时启动）。
    pub bt: Arc<BtHost>,
    /// 每个租约任务一个独占子目录的落盘根目录。
    pub tasks_dir: PathBuf,
    pub uploader: Uploader,
    pub socks: Arc<SocksEgress>,
    /// 节点磁盘账本（全部任务共享）。
    pub ledger: DiskLedger,
    /// HTTP 来源用的客户端：经本机 SOCKS 出口（连接期校验逐跳生效），见 [`crate::http_source::build_client`]。
    pub source_http: reqwest::Client,
    /// 分片大小公式的下限；生产恒为 [`parts::MIN_PART_BYTES`]（与 FluxCloud 同一个公式）。
    pub min_part_bytes: u64,
    /// 等服务端内容匹配指令的总时长上限（每任务一份）；生产恒为 [`crate::content_match::HOLD_BUDGET`]。
    pub hold_budget: Duration,
    pub cancel: CancellationToken,
}

impl TaskEnv {
    /// 租约任务的独占落盘目录（以租约任务 ID 命名）。
    #[must_use]
    pub fn task_dir(&self, lease_task_id: &str) -> PathBuf {
        self.tasks_dir.join(lease_task_id)
    }
}

/// 任务停止的原因（除成功之外）。
#[derive(Debug)]
pub enum Stop {
    /// 租约丢失 / 节点无效：不再回报，清本地文件。
    Gone,
    /// 服务端取消，或 worker 正在退出：不回报 `fail`。
    Canceled,
    Fail {
        code: &'static str,
        message: String,
        retryable: bool,
        /// 网络失败类别（节点 API `fail.net`）：只有 `source_unreachable` 带。
        net: Option<&'static str>,
    },
}

impl Stop {
    pub(crate) fn fail(code: &'static str, message: impl Into<String>, retryable: bool) -> Self {
        Self::Fail {
            code,
            message: message.into(),
            retryable,
            net: None,
        }
    }

    /// 来源在本节点所在网络不可达（探测 / 首请求全部尝试都是传输层失败）：换区域 / 稍后可能就通，可重试。
    pub(crate) fn unreachable(message: impl Into<String>, class: NetClass) -> Self {
        Self::Fail {
            code: "source_unreachable",
            message: message.into(),
            retryable: true,
            net: Some(class.as_str()),
        }
    }
}

/// 节点 API 错误 -> 任务停止原因：租约丢失 / 节点无效放弃任务；422 与其它不可重试的 4xx 不换节点重试。
pub(crate) fn api_stop(context: &str, error: ApiError) -> Stop {
    match error {
        ApiError::LeaseLost | ApiError::Unauthorized => Stop::Gone,
        ApiError::Validation(_) | ApiError::Rejected { .. } => {
            Stop::fail("node_api_rejected", format!("{context}: {error}"), false)
        }
        other => Stop::fail("node_api", format!("{context}: {other}"), true),
    }
}

/// 账本预留失败 -> 任务停止原因：超过账本总容量不可重试（换节点同样没有这么大的盘），暂时被别的任务占着可重试。
pub(crate) fn reserve_stop(error: ReserveError) -> Stop {
    match error {
        ReserveError::Canceled => Stop::Canceled,
        ReserveError::ExceedsCapacity { .. } => {
            Stop::fail("exceeds_node_disk", error.to_string(), false)
        }
        ReserveError::Busy { .. } => Stop::fail("disk_busy", error.to_string(), true),
    }
}

/// 等账本等满 [`LEDGER_WAIT_MAX`] 仍没有空位：可重试（别的节点的盘也许有空）。
pub(crate) fn ledger_wait_stop(waited: Duration) -> Stop {
    Stop::fail(
        "disk_busy",
        format!(
            "等待节点磁盘账本 {} 秒仍没有空位（被同一节点上的其它任务占着）",
            waited.as_secs()
        ),
        true,
    )
}

/// 等待账本的节奏：[`LEDGER_WAIT_PACING`] 是生产值，单测用更短的。
#[derive(Clone, Copy, Debug)]
pub(crate) struct WaitPacing {
    /// 等待期间每隔多久做一次心跳（续租 / 进度回报）。
    pub(crate) tick: Duration,
    /// 最长等多久，超过以可重试的 `disk_busy` 放弃。
    pub(crate) max: Duration,
}

pub(crate) const LEDGER_WAIT_PACING: WaitPacing = WaitPacing {
    tick: TICK,
    max: LEDGER_WAIT_MAX,
};

/// 等一个账本请求（[`DiskLedger::reserve`] / [`Reservation::grow`] 的 future）：排在账本的先来先服务队列里，
/// 等待期间每个 `pacing.tick` 用 `reporter` 做一次续租心跳（它返回的停止原因原样上抛），租约 / 任务被取消
/// 返回 [`Stop::Canceled`]，等满 `pacing.max` 返回可重试的 `disk_busy`，超过账本总量不等直接报
/// `exceeds_node_disk`。future 在任何一条退出路径上被丢弃都会让出排队位置并归还已授予的预留。
///
/// # Errors
/// 见上。
pub(crate) async fn wait_ledger<T>(
    wait: impl Future<Output = Result<T, ReserveError>>,
    pacing: WaitPacing,
    reporter: &mut Reporter,
    bytes_done: u64,
    bytes_total: Option<u64>,
) -> Result<T, Stop> {
    let started = Instant::now();
    tokio::pin!(wait);
    let mut ticker =
        tokio::time::interval_at(tokio::time::Instant::now() + pacing.tick, pacing.tick);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            outcome = &mut wait => return outcome.map_err(reserve_stop),
            _ = ticker.tick() => {}
        }
        let waited = started.elapsed();
        if waited >= pacing.max {
            return Err(ledger_wait_stop(waited));
        }
        reporter.maybe_report(bytes_done, bytes_total).await?;
    }
}

/// 租约里的来源（已校验）。
#[derive(Debug, PartialEq, Eq)]
pub enum Prepared {
    /// HTTP(S) 来源：视频地址与分轨来源的音频地址（都已校验为带主机的 http(s) 地址）。
    Http {
        url: String,
        audio_url: Option<String>,
    },
    /// 种子 / 磁力来源。
    Bt(BtInput),
}

/// 来源翻译失败的原因。
#[derive(Debug, PartialEq, Eq)]
pub enum PrepareError {
    /// 来源不合法（协议不是 http(s) / magnet、种子无法解析等）。
    Invalid(String),
    /// 来源是 HLS / DASH 分段清单（地址路径以 `.m3u8` / `.m3u` / `.mpd` 结尾）：云端离线下载不支持，不必联网探测。
    Segmented,
}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => f.write_str(reason),
            Self::Segmented => f.write_str(SEGMENTED_UNSUPPORTED),
        }
    }
}

impl PrepareError {
    fn into_stop(self) -> Stop {
        match self {
            Self::Invalid(reason) => Stop::fail("source_invalid", reason, false),
            Self::Segmented => Stop::fail("source_unsupported", SEGMENTED_UNSUPPORTED, false),
        }
    }
}

impl From<String> for PrepareError {
    fn from(reason: String) -> Self {
        Self::Invalid(reason)
    }
}

impl From<&str> for PrepareError {
    fn from(reason: &str) -> Self {
        Self::Invalid(reason.to_owned())
    }
}

/// 校验一个 HTTP 来源地址（视频或音频）：必须是带主机的 http(s) 地址，且不是 HLS / DASH 分段清单。
fn parse_http_source(text: &str, what: &str) -> Result<url::Url, PrepareError> {
    let parsed =
        url::Url::parse(text.trim()).map_err(|error| format!("{what}地址无效: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
        return Err("HTTP 来源只接受带主机的 http(s) 地址".into());
    }
    if is_segmented_url(parsed.as_str()) {
        return Err(PrepareError::Segmented);
    }
    Ok(parsed)
}

/// # Errors
/// 来源不合法（协议不是 http(s) / magnet、种子为空或过大等），或是 HLS / DASH 分段清单。
pub fn prepare(task: &LeasedTask) -> Result<Prepared, PrepareError> {
    match task.source.kind {
        SourceKind::Http => {
            let text = task.source.url.as_deref().unwrap_or_default();
            let parsed = parse_http_source(text, "来源")?;
            let audio_url = match task.source.audio_url.as_deref() {
                Some(audio) => Some(String::from(parse_http_source(audio, "音频来源")?)),
                None => None,
            };
            Ok(Prepared::Http {
                url: parsed.into(),
                audio_url,
            })
        }
        SourceKind::Magnet => {
            let text = task.source.url.as_deref().unwrap_or_default().trim();
            if !text
                .get(..7)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("magnet:"))
            {
                return Err("磁力来源必须以 magnet: 开头".into());
            }
            Ok(Prepared::Bt(BtInput::Magnet(text.to_owned())))
        }
        SourceKind::Torrent => {
            let encoded = task.source.torrent_base64.as_deref().unwrap_or_default();
            let bytes = STANDARD
                .decode(encoded.trim())
                .map_err(|error| format!("种子 base64 无效: {error}"))?;
            if bytes.is_empty() || bytes.len() > MAX_TORRENT_BYTES {
                return Err("种子为空或超过 8 MiB".into());
            }
            Ok(Prepared::Bt(BtInput::Torrent(bytes)))
        }
    }
}

/// 引擎报错文本 -> (失败码, 是否值得换节点重试, 网络失败类别)。
///
/// 文案里带传输层失败信号（本机出口的 SOCKS 应答措辞，或引擎的 `[net:<code>]` 标签）= 来源在本节点所在网络
/// 连不上（`source_unreachable`，带类别）；它先于下面的关键词判定，因为 TLS 失败文本（`invalid peer
/// certificate`）会撞上「invalid」。
#[must_use]
pub fn classify_engine_error(message: &str) -> (&'static str, bool, Option<NetClass>) {
    let lower = message.to_ascii_lowercase();
    if lower.contains("no space left") || lower.contains("disk full") || lower.contains("enospc") {
        return ("disk_full", true, None);
    }
    if let Some(class) = classify_text(message) {
        return ("source_unreachable", true, Some(class));
    }
    let permanent = [
        "404",
        "403",
        "401",
        "410",
        "not found",
        "forbidden",
        "unauthorized",
        "unsupported",
        "invalid",
        "unexpected status",
    ];
    if permanent.iter().any(|needle| lower.contains(needle)) {
        return ("source_unavailable", false, None);
    }
    ("fetch_failed", true, None)
}

/// reqwest 经本机 SOCKS 出口失败时的措辞是 `error connecting to socks proxy → SOCKS error: connection refused`，
/// 读起来像代理坏了；实际是出口已经回了 SOCKS 应答码（TCP `connect` 被目标拒绝 / 不可达），问题在目标侧。
/// 出口自身起不来是另一种文本（`Connection refused (os error ..)` 不带 `SOCKS error`），不受影响。
#[must_use]
pub fn humanize_egress_error(message: &str) -> String {
    message.replace(
        "error connecting to socks proxy → SOCKS error:",
        "经节点本机出口连接目标失败，目标侧结果:",
    )
}

/// 运行一个取源任务直到结束，并在结束后清理本地目录与账本预留。
pub async fn run_fetch(env: TaskEnv, leased: LeasedTask) {
    let save_dir = env.task_dir(&leased.task_id);
    let mut held: Option<Reservation> = None;
    let outcome = drive(&env, &leased, &save_dir, &mut held).await;
    match outcome {
        Ok(()) => tracing::info!(task = %leased.task_id, "fetch task completed"),
        Err(Stop::Gone) => tracing::warn!(task = %leased.task_id, "lease lost, task abandoned"),
        Err(Stop::Canceled) => tracing::info!(task = %leased.task_id, "fetch task canceled"),
        Err(Stop::Fail {
            code,
            message,
            retryable,
            net,
        }) => {
            tracing::warn!(task = %leased.task_id, code, %message, retryable, ?net, "fetch task failed");
            report_fail(&env.client, &leased, code, &message, retryable, net).await;
        }
    }
    cleanup(&save_dir).await;
    // 文件都删完了才把空间还给账本。
    drop(held);
}

pub(crate) async fn report_fail(
    client: &NodeClient,
    leased: &LeasedTask,
    code: &str,
    message: &str,
    retryable: bool,
    net: Option<&str>,
) {
    let request = FailRequest {
        task_id: &leased.task_id,
        lease_epoch: leased.lease_epoch,
        code,
        message,
        retryable,
        net,
    };
    match client.post_retry::<_, Empty>("fail", &request, 5).await {
        Ok(_) => {}
        Err(error) if error.is_task_gone() => {
            tracing::warn!(task = %leased.task_id, "fail report skipped: lease already gone");
        }
        Err(error) => tracing::warn!(task = %leased.task_id, %error, "fail report failed"),
    }
}

pub(crate) async fn cleanup(save_dir: &Path) {
    match tokio::fs::remove_dir_all(save_dir).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(dir = %save_dir.display(), %error, "remove task directory failed");
        }
    }
}

async fn drive(
    env: &TaskEnv,
    leased: &LeasedTask,
    save_dir: &Path,
    held: &mut Option<Reservation>,
) -> Result<(), Stop> {
    // 全部文件都已在服务端落定（`done`，或每个分片服务端都已有；上一个节点已传完、只差收尾）：不取源，直接收尾。
    // 部分清单（`partialFiles`）只列出已匹配的文件，其余文件还没登记，不能据此收尾。
    if !leased.partial_files
        && let Some(files) = settled_complete_files(&leased.files, env.min_part_bytes)
    {
        return send_complete(&env.client, &leased.task_id, leased.lease_epoch, &files).await;
    }
    let prepared = prepare(leased).map_err(PrepareError::into_stop)?;
    match tokio::fs::remove_dir_all(save_dir).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(Stop::fail(
                "local_io",
                format!("清理任务目录失败: {error}"),
                true,
            ));
        }
    }
    tokio::fs::create_dir_all(save_dir)
        .await
        .map_err(|error| Stop::fail("local_io", format!("创建任务目录失败: {error}"), true))?;
    match prepared {
        Prepared::Http { url, audio_url } => {
            crate::relay::run(env, leased, url, audio_url, save_dir).await
        }
        Prepared::Bt(input) => {
            classify_bt_failure(crate::bt_relay::run(env, leased, input, save_dir, held).await)
        }
    }
}

/// BT 会话侧的失败（`fetch_failed`）按文案归类：传输层失败带网络类别、磁盘满与永久性来源错误各有失败码。
fn classify_bt_failure(outcome: Result<(), Stop>) -> Result<(), Stop> {
    match outcome {
        Err(Stop::Fail {
            code: "fetch_failed",
            message,
            retryable,
            ..
        }) => {
            let (code, retryable_by_class, class) = classify_engine_error(&message);
            let message = humanize_egress_error(&message);
            Err(match class {
                Some(class) => Stop::unreachable(message, class),
                None => Stop::fail(code, message, retryable && retryable_by_class),
            })
        }
        other => other,
    }
}

/// 进度回报：攒着待回报的分片，按节奏（或攒够）发 `progress`；收尾 `complete` 之前再 [`Reporter::flush`] 一次。
pub(crate) struct Reporter {
    client: Arc<NodeClient>,
    task_id: String,
    epoch: i64,
    /// 已上传、待经 `progress` 回报的分片。
    pub(crate) pending_parts: Vec<PartEntry>,
    next_progress: Instant,
    last_report: Instant,
    /// 服务端文件指令（`hold` / `sample` / `skip`）的最新快照：每次 `progress` 应答都并入；任务内别处
    /// （各轨的取样门、BT 驱动）共享同一份。
    directives: Arc<Directives>,
}

impl Reporter {
    pub(crate) fn new(
        client: Arc<NodeClient>,
        task_id: &str,
        epoch: i64,
        hold_budget: Duration,
    ) -> Self {
        let now = Instant::now();
        Self {
            client,
            task_id: task_id.to_owned(),
            epoch,
            pending_parts: Vec::new(),
            directives: Arc::new(Directives::new(hold_budget)),
            next_progress: now + PROGRESS_EVERY,
            last_report: now,
        }
    }

    /// 服务端文件指令的最新快照（共享句柄）：Reporter 之外也经它读指令、等预算。
    pub(crate) fn directives(&self) -> &Arc<Directives> {
        &self.directives
    }

    /// 刚发过别的请求（登记）：下一次例行回报从现在起算。
    pub(crate) fn postpone(&mut self) {
        self.next_progress = Instant::now() + PROGRESS_EVERY;
    }

    /// 发一次 `progress`（带待回报的分片）；`attempts` 是 [`NodeClient::post_retry`] 的尝试次数。
    async fn send(
        &self,
        bytes_done: u64,
        bytes_total: Option<u64>,
        attempts: u32,
    ) -> Result<ProgressResponse, ApiError> {
        let parts = (!self.pending_parts.is_empty()).then_some(self.pending_parts.as_slice());
        let request = ProgressRequest {
            task_id: &self.task_id,
            lease_epoch: self.epoch,
            bytes_done,
            bytes_total,
            files: None,
            parts,
            private: None,
            torrent_info: None,
            samples: None,
        };
        self.client.post_retry("progress", &request, attempts).await
    }

    /// 到点（或攒够分片）才发；暂时发不出去不影响取源，待回报的分片保留到下一次。
    pub(crate) async fn maybe_report(
        &mut self,
        bytes_done: u64,
        bytes_total: Option<u64>,
    ) -> Result<(), Stop> {
        let now = Instant::now();
        let early = self.pending_parts.len() >= MAX_PENDING_PARTS
            && now.duration_since(self.last_report) >= EARLY_REPORT_GAP;
        if !(early || now >= self.next_progress) {
            return Ok(());
        }
        self.last_report = now;
        match self.send(bytes_done, bytes_total, 1).await {
            Ok(response) => {
                self.pending_parts.clear();
                self.next_progress = now + PROGRESS_EVERY;
                if response.canceled {
                    return Err(Stop::Canceled);
                }
                self.directives.absorb(&response);
                Ok(())
            }
            Err(ApiError::LeaseLost | ApiError::Unauthorized) => Err(Stop::Gone),
            // 同一个请求体重发不会成功（422 / 其它 4xx）：立即失败，不换节点重试。
            Err(error @ (ApiError::Validation(_) | ApiError::Rejected { .. })) => {
                Err(api_stop("进度回报被拒绝", error))
            }
            Err(error) => {
                tracing::warn!(task = %self.task_id, %error, "progress report failed");
                self.next_progress = now + PROGRESS_RETRY;
                Ok(())
            }
        }
    }

    /// 立即发一次 `progress`（带待回报的分片），把应答里的指令并入快照：等服务端指令（`hold`）时按建议间隔
    /// 轮询用。
    ///
    /// # Errors
    /// 租约丢失 / 节点失效、服务端要求取消，或回报失败（带重试之后）。
    pub(crate) async fn report_now(
        &mut self,
        bytes_done: u64,
        bytes_total: Option<u64>,
    ) -> Result<(), Stop> {
        self.last_report = Instant::now();
        let response = self
            .send(bytes_done, bytes_total, 4)
            .await
            .map_err(|error| api_stop("回报进度失败", error))?;
        self.pending_parts.clear();
        self.next_progress = Instant::now() + PROGRESS_EVERY;
        if response.canceled {
            return Err(Stop::Canceled);
        }
        self.directives.absorb(&response);
        Ok(())
    }

    /// 收尾 `complete` 之前把攒着的分片再报一次（带重试）。这只是个提示：服务端在 `complete` 时会自己
    /// `list_parts` 对账，所以除了租约丢失 / 节点失效（放弃任务）和服务端要求取消之外，回报失败只记一条警告、
    /// 照常去发 `complete`，不让一次回报抖动白白作废一个已经传完的任务。
    ///
    /// # Errors
    /// 租约丢失 / 节点失效（[`Stop::Gone`]）或服务端要求取消（[`Stop::Canceled`]）。
    pub(crate) async fn flush(
        &mut self,
        bytes_done: u64,
        bytes_total: Option<u64>,
    ) -> Result<(), Stop> {
        self.last_report = Instant::now();
        match self.send(bytes_done, bytes_total, FLUSH_ATTEMPTS).await {
            Ok(response) => {
                self.pending_parts.clear();
                self.next_progress = Instant::now() + PROGRESS_EVERY;
                if response.canceled {
                    return Err(Stop::Canceled);
                }
                self.directives.absorb(&response);
                Ok(())
            }
            Err(ApiError::LeaseLost | ApiError::Unauthorized) => Err(Stop::Gone),
            Err(error) => {
                tracing::warn!(
                    task = %self.task_id,
                    %error,
                    "final progress flush failed; complete reconciles the uploaded parts"
                );
                Ok(())
            }
        }
    }

    /// 任务已经失败、正要退出：把攒着的已上传分片登记再报一次（带重试），下一个节点续租时少重传。尽力而为——
    /// 这不能掩盖原来的失败，所以回报的任何结果（租约已丢失、服务端要求取消、网络错误）都只记日志。
    pub(crate) async fn flush_before_fail(&mut self, bytes_done: u64, bytes_total: Option<u64>) {
        if self.pending_parts.is_empty() {
            return;
        }
        if let Err(stop) = self.flush(bytes_done, bytes_total).await {
            tracing::debug!(task = %self.task_id, ?stop, "pending parts not flushed before the failure report");
        }
    }
}

/// 租约里这个文件在服务端已经落定：`done`，或者每个分片服务端都已有（空文件没有分片，恒为真）。
fn lease_file_settled(file: &LeasedFile, floor: u64) -> bool {
    if file.done {
        return true;
    }
    let part_bytes = parts::effective_part_bytes(file.part_bytes, file.size, floor);
    let have: BTreeSet<u32> = file.done_parts.iter().copied().collect();
    (1..=parts::part_count(file.size, part_bytes)).all(|number| have.contains(&number))
}

/// 租约里每个文件都已落定时，收尾要带的文件（`done` 的不带，服务端已经落定过了）；清单为空或还有没做完的
/// 文件返回 `None`。
fn settled_complete_files(files: &[LeasedFile], floor: u64) -> Option<Vec<CompleteFile>> {
    if files.is_empty() || !files.iter().all(|file| lease_file_settled(file, floor)) {
        return None;
    }
    Some(
        files
            .iter()
            .filter(|file| !file.done)
            .map(|file| CompleteFile {
                idx: file.idx,
                size: file.size,
            })
            .collect(),
    )
}

/// 租约里已落定的字节数与文件总大小：等账本期间续租心跳报给服务端的进度（清单为空时是 `(0, None)`）。
pub(crate) fn lease_progress(leased: &LeasedTask, floor: u64) -> (u64, Option<u64>) {
    if leased.files.is_empty() {
        return (0, None);
    }
    let mut done = 0u64;
    let mut total = 0u64;
    for file in &leased.files {
        total = total.saturating_add(file.size);
        let settled = if file.done {
            file.size
        } else {
            let part_bytes = parts::effective_part_bytes(file.part_bytes, file.size, floor);
            let have: BTreeSet<u32> = file.done_parts.iter().copied().collect();
            crate::relay::settled_bytes(file.size, part_bytes, &have)
        };
        done = done.saturating_add(settled);
    }
    // 只列出部分文件（`partialFiles`）时总量未知：已落定的字节照算，总量等登记后再报。
    (done.min(total), (!leased.partial_files).then_some(total))
}

/// 发 `complete`（可重试；重发幂等，服务端已接受时再次回 202）。
pub(crate) async fn send_complete(
    client: &NodeClient,
    task_id: &str,
    lease_epoch: i64,
    files: &[CompleteFile],
) -> Result<(), Stop> {
    let request = CompleteRequest {
        task_id,
        lease_epoch,
        files,
    };
    client
        .post_retry::<_, Empty>("complete", &request, 5)
        .await
        .map_err(|error| api_stop("complete 被拒绝", error))?;
    Ok(())
}

/// 只数字节数的 `Write`：不分配地量出序列化后的长度。
struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn json_len(value: &impl serde::Serialize) -> usize {
    let mut counter = ByteCounter(0);
    match serde_json::to_writer(&mut counter, value) {
        Ok(()) => counter.0,
        Err(_) => usize::MAX,
    }
}

/// 收尾 `complete` 请求体的字节数（每个文件一条 `{idx, size}`，上界按全部文件都要带计）。
pub(crate) fn complete_body_len(task_id: &str, lease_epoch: i64, layout: &[FileLayout]) -> usize {
    let files: Vec<CompleteFile> = layout
        .iter()
        .map(|file| CompleteFile {
            idx: file.idx,
            size: file.size,
        })
        .collect();
    json_len(&CompleteRequest {
        task_id,
        lease_epoch,
        files: &files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leased(idx: u32, size: u64, done: bool) -> LeasedFile {
        LeasedFile {
            idx,
            path: format!("f{idx}"),
            size,
            upload_id: None,
            done_parts: Vec::new(),
            done,
            part_bytes: None,
            validator: None,
        }
    }

    #[test]
    fn socks_reply_errors_are_reported_as_target_side_failures() {
        let raw = "probes failed: plain GET=network-error: error sending request for url (http://x/a) → client error (Connect) → error connecting to socks proxy → SOCKS error: connection refused [net:connect]";
        let text = humanize_egress_error(raw);
        assert!(text.contains("经节点本机出口连接目标失败，目标侧结果: connection refused"));
        assert!(!text.contains("error connecting to socks proxy"));
        // 出口替目标报告了「拒绝连接」：来源在本节点网络连不上，带类别，可重试。
        assert_eq!(
            classify_engine_error(raw),
            ("source_unreachable", true, Some(NetClass::Refused))
        );
        let other = "probes failed: plain GET=404";
        assert_eq!(humanize_egress_error(other), other);
        assert_eq!(
            classify_engine_error(other),
            ("source_unavailable", false, None)
        );
        assert_eq!(
            classify_engine_error("write failed: No space left on device"),
            ("disk_full", true, None)
        );
        assert_eq!(
            classify_engine_error("metadata timeout"),
            ("fetch_failed", true, None)
        );
    }

    #[test]
    fn engine_failure_tags_map_to_their_net_class() {
        for (tag, class) in [
            ("dns", NetClass::Dns),
            ("refused", NetClass::Refused),
            ("connect-timeout", NetClass::Timeout),
            ("timeout", NetClass::Timeout),
            ("unreachable", NetClass::Unreachable),
            ("reset", NetClass::Reset),
            ("tls", NetClass::Tls),
            ("connect", NetClass::Connect),
        ] {
            let raw = format!("peer handshake failed [net:{tag}]");
            assert_eq!(
                classify_engine_error(&raw),
                ("source_unreachable", true, Some(class)),
                "{tag}"
            );
        }
        // 断流 / 停滞不是「连不上」：仍按普通可重试失败处理。
        for tag in ["interrupted", "stalled"] {
            let raw = format!("read failed [net:{tag}]");
            assert_eq!(
                classify_engine_error(&raw),
                ("fetch_failed", true, None),
                "{tag}"
            );
        }
        // TLS 失败文本含「invalid」：分类先于关键词判定，不会被当成永久性来源错误。
        assert_eq!(
            classify_engine_error("invalid peer certificate: UnknownIssuer [net:tls]"),
            ("source_unreachable", true, Some(NetClass::Tls))
        );
        // 没有传输层信号的永久性失败不受影响。
        assert_eq!(
            classify_engine_error("unexpected status 403"),
            ("source_unavailable", false, None)
        );
    }

    #[test]
    fn unreachable_stops_carry_the_class_and_are_retryable() {
        let stop = Stop::unreachable("连不上", NetClass::Tls);
        assert!(matches!(
            stop,
            Stop::Fail {
                code: "source_unreachable",
                retryable: true,
                net: Some("tls"),
                ..
            }
        ));
        assert!(matches!(
            Stop::fail("fetch_failed", "x", true),
            Stop::Fail { net: None, .. }
        ));
    }

    fn http_task(url: &str, audio: Option<&str>) -> LeasedTask {
        LeasedTask {
            task_id: "t".to_owned(),
            lease_epoch: 1,
            lease_secs: 90,
            mode: crate::wire::TaskMode::Fetch,
            name: String::new(),
            source: crate::wire::TaskSource {
                kind: crate::wire::SourceKind::Http,
                url: Some(url.to_owned()),
                torrent_base64: None,
                audio_url: audio.map(str::to_owned),
                request: None,
            },
            files: Vec::new(),
            partial_files: false,
            probe: None,
        }
    }

    #[test]
    fn prepare_rejects_manifest_urls_before_any_network_access() {
        for url in [
            "https://e.test/live/index.m3u8",
            "https://e.test/live/INDEX.M3U8?token=a.b#frag",
            "https://e.test/a.m3u",
            "https://e.test/manifest.mpd",
        ] {
            let error = prepare(&http_task(url, None)).err();
            assert_eq!(error, Some(PrepareError::Segmented), "{url}");
            assert!(matches!(
                error.map(PrepareError::into_stop),
                Some(Stop::Fail {
                    code: "source_unsupported",
                    retryable: false,
                    ..
                })
            ));
        }
        // 后缀只看路径：query 里带 `.m3u8` 的普通文件、路径中间的 `.mpd` 不算。
        for url in [
            "https://e.test/video.mp4?format=a.m3u8",
            "https://e.test/a.mpd/video.mp4",
        ] {
            assert!(prepare(&http_task(url, None)).is_ok(), "{url}");
        }
        // 音频地址同样检查。
        let error = prepare(&http_task(
            "https://e.test/v.mp4",
            Some("https://e.test/a.mpd"),
        ))
        .err();
        assert_eq!(error, Some(PrepareError::Segmented));
    }

    #[test]
    fn prepare_carries_a_valid_audio_url_and_rejects_a_bad_one() {
        let prepared = prepare(&http_task(
            "https://e.test/v.mp4",
            Some(" https://e.test/a.m4a "),
        ))
        .unwrap();
        assert_eq!(
            prepared,
            Prepared::Http {
                url: "https://e.test/v.mp4".to_owned(),
                audio_url: Some("https://e.test/a.m4a".to_owned()),
            }
        );
        let plain = prepare(&http_task("https://e.test/v.mp4", None)).unwrap();
        assert!(matches!(
            plain,
            Prepared::Http {
                audio_url: None,
                ..
            }
        ));
        for bad in ["ftp://e.test/a.m4a", "not a url", "magnet:?xt=urn:btih:abc"] {
            let error = prepare(&http_task("https://e.test/v.mp4", Some(bad))).err();
            assert!(matches!(error, Some(PrepareError::Invalid(_))), "{bad}");
        }
    }

    #[test]
    fn complete_body_length_is_exact() {
        let layout: Vec<FileLayout> = (0..50u32)
            .map(|idx| FileLayout {
                idx,
                path: format!("dir/file-{idx}.bin"),
                size: u64::from(idx) * 1_000_003,
            })
            .collect();
        let files: Vec<CompleteFile> = layout
            .iter()
            .map(|file| CompleteFile {
                idx: file.idx,
                size: file.size,
            })
            .collect();
        let real = serde_json::to_vec(&CompleteRequest {
            task_id: "task-1",
            lease_epoch: 3,
            files: &files,
        })
        .unwrap();
        assert_eq!(complete_body_len("task-1", 3, &layout), real.len());
    }

    #[test]
    fn oversized_complete_payload_is_detected_before_registering() {
        // 每个文件的 `complete` 条目约 24 字节：20 万个文件必然超过 4 MiB，而登记清单（无路径时）远小于它。
        let layout: Vec<FileLayout> = (0..200_000u32)
            .map(|idx| FileLayout {
                idx,
                path: String::new(),
                size: 1,
            })
            .collect();
        let len = complete_body_len("t", 1, &layout);
        assert!(len > MAX_REGISTER_BODY_BYTES, "len = {len}");
    }

    #[test]
    fn client_errors_do_not_trigger_a_retry_elsewhere() {
        assert!(matches!(
            api_stop("x", ApiError::Validation("bad".into())),
            Stop::Fail {
                retryable: false,
                ..
            }
        ));
        assert!(matches!(
            api_stop(
                "x",
                ApiError::Rejected {
                    status: 404,
                    code: String::new(),
                    message: String::new()
                }
            ),
            Stop::Fail {
                retryable: false,
                ..
            }
        ));
        assert!(matches!(
            api_stop("x", ApiError::Transport("reset".into())),
            Stop::Fail {
                retryable: true,
                ..
            }
        ));
        assert!(matches!(
            api_stop("x", ApiError::ClockSkew),
            Stop::Fail {
                retryable: true,
                ..
            }
        ));
        assert!(matches!(api_stop("x", ApiError::LeaseLost), Stop::Gone));
    }

    #[test]
    fn ledger_refusals_are_classified_by_whether_waiting_could_help() {
        // 超过账本总量：换节点也一样（节点盘大小同构），不重试。
        assert!(matches!(
            reserve_stop(ReserveError::ExceedsCapacity {
                requested: 9,
                capacity: 5
            }),
            Stop::Fail {
                code: "exceeds_node_disk",
                retryable: false,
                ..
            }
        ));
        // 此刻被别的任务占着：稍后 / 换节点可以。
        assert!(matches!(
            reserve_stop(ReserveError::Busy {
                requested: 3,
                available: 1
            }),
            Stop::Fail {
                code: "disk_busy",
                retryable: true,
                ..
            }
        ));
        assert!(matches!(
            reserve_stop(ReserveError::Canceled),
            Stop::Canceled
        ));
    }

    fn full_leased(idx: u32, size: u64, done_parts: Vec<u32>) -> LeasedFile {
        LeasedFile {
            done_parts,
            ..leased(idx, size, false)
        }
    }

    #[test]
    fn a_lease_whose_files_are_all_settled_completes_without_the_engine() {
        let floor = parts::MIN_PART_BYTES;
        // 40 MiB / 16 MiB = 3 片：done 的不带，分片齐全的带 `{idx, size}`，空文件（没有分片）恒落定。
        let files = [
            leased(0, 5, true),
            full_leased(1, 40 * 1024 * 1024, vec![1, 2, 3]),
            full_leased(2, 0, Vec::new()),
        ];
        let complete = settled_complete_files(&files, floor).unwrap();
        let listed: Vec<(u32, u64)> = complete.iter().map(|file| (file.idx, file.size)).collect();
        assert_eq!(listed, vec![(1, 40 * 1024 * 1024), (2, 0)]);
    }

    #[test]
    fn a_lease_with_a_missing_part_or_no_files_still_needs_the_engine() {
        let floor = parts::MIN_PART_BYTES;
        assert!(settled_complete_files(&[], floor).is_none());
        let files = [
            leased(0, 5, true),
            full_leased(1, 40 * 1024 * 1024, vec![1, 3]),
        ];
        assert!(settled_complete_files(&files, floor).is_none());
    }

    #[test]
    fn lease_progress_counts_done_files_and_settled_parts() {
        let floor = parts::MIN_PART_BYTES;
        let task = LeasedTask {
            task_id: "t".to_owned(),
            lease_epoch: 1,
            lease_secs: 90,
            mode: crate::wire::TaskMode::Fetch,
            name: String::new(),
            source: crate::wire::TaskSource {
                kind: crate::wire::SourceKind::Http,
                url: None,
                torrent_base64: None,
                audio_url: None,
                request: None,
            },
            files: vec![
                leased(0, 100, true),
                full_leased(1, 40 * 1024 * 1024, vec![1, 3]),
            ],
            partial_files: false,
            probe: None,
        };
        // 片 1 = 16 MiB，片 3 = 8 MiB（40 - 32）。
        let expected = 100 + 24 * 1024 * 1024;
        assert_eq!(
            lease_progress(&task, floor),
            (expected, Some(100 + 40 * 1024 * 1024))
        );
        let empty = LeasedTask {
            files: Vec::new(),
            ..task
        };
        assert_eq!(lease_progress(&empty, floor), (0, None));
        let partial = LeasedTask {
            files: vec![leased(0, 100, true)],
            partial_files: true,
            ..empty
        };
        assert_eq!(lease_progress(&partial, floor), (100, None));
    }

    fn test_reporter() -> Reporter {
        let policy = Arc::new(
            crate::ssrf::Policy::new(&[], &["127.0.0.0/8".to_owned()], Vec::new()).unwrap(),
        );
        let client =
            Arc::new(NodeClient::new(&["http://127.0.0.1:9".to_owned()], policy, None).unwrap());
        Reporter::new(client, "task", 1, crate::content_match::HOLD_BUDGET)
    }

    const FAST_WAIT: WaitPacing = WaitPacing {
        tick: Duration::from_millis(10),
        max: Duration::from_millis(80),
    };

    #[tokio::test]
    async fn waiting_on_the_ledger_gives_up_with_a_retryable_disk_busy_after_the_cap() {
        let ledger = crate::ledger::DiskLedger::new(100);
        let cancel = CancellationToken::new();
        let held = ledger.try_reserve(80).unwrap();
        let mut reporter = test_reporter();
        let stop = wait_ledger(
            ledger.reserve(50, &cancel),
            FAST_WAIT,
            &mut reporter,
            0,
            None,
        )
        .await
        .err()
        .unwrap();
        assert!(
            matches!(
                stop,
                Stop::Fail {
                    code: "disk_busy",
                    retryable: true,
                    ..
                }
            ),
            "{stop:?}"
        );
        assert_eq!(ledger.waiters(), 0, "放弃后让出排队位置");
        assert_eq!(ledger.reserved(), 80);
        drop(held);
    }

    #[tokio::test]
    async fn waiting_on_the_ledger_returns_the_reservation_once_space_frees_up() {
        let ledger = crate::ledger::DiskLedger::new(100);
        let cancel = CancellationToken::new();
        let held = ledger.try_reserve(80).unwrap();
        let mut reporter = test_reporter();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            drop(held);
        });
        let pacing = WaitPacing {
            tick: Duration::from_millis(10),
            max: Duration::from_secs(30),
        };
        let reservation = wait_ledger(ledger.reserve(50, &cancel), pacing, &mut reporter, 0, None)
            .await
            .unwrap();
        assert_eq!(reservation.bytes(), 50);
        assert_eq!(ledger.reserved(), 50);
        release.await.unwrap();
    }

    #[tokio::test]
    async fn waiting_on_the_ledger_honors_cancel_and_never_waits_for_an_impossible_size() {
        let ledger = crate::ledger::DiskLedger::new(100);
        let cancel = CancellationToken::new();
        let held = ledger.try_reserve(80).unwrap();
        let mut reporter = test_reporter();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            trigger.cancel();
        });
        let pacing = WaitPacing {
            tick: Duration::from_millis(10),
            max: Duration::from_secs(30),
        };
        let stop = wait_ledger(ledger.reserve(50, &cancel), pacing, &mut reporter, 0, None)
            .await
            .err()
            .unwrap();
        assert!(matches!(stop, Stop::Canceled), "{stop:?}");
        // 超过账本总量：立刻不可重试地失败，不排队。
        let stop = wait_ledger(
            ledger.reserve(101, &CancellationToken::new()),
            pacing,
            &mut reporter,
            0,
            None,
        )
        .await
        .err()
        .unwrap();
        assert!(
            matches!(
                stop,
                Stop::Fail {
                    code: "exceeds_node_disk",
                    retryable: false,
                    ..
                }
            ),
            "{stop:?}"
        );
        drop(held);
    }
}
