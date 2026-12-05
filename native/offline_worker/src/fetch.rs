//! 取源任务（`mode = "fetch"`）：按来源类型走两条路径，共用同一份节点磁盘账本（[`crate::ledger`]）。
//!
//! - **HTTP / HTTPS**：[`crate::relay`] 有界窗口中转——边下边传边删，本地盘只放「已下载、还没传完」的分片窗口，
//!   引擎不参与。
//! - **BT（种子 / 磁力）**：建引擎任务，每 500ms 读一次引擎状态快照（[`crate::source`]），凡是字节已全部落盘的
//!   分片（每个文件的分片大小见 [`crate::parts::part_bytes`]，租约里的 `partBytes` 优先）就立即起一个上传
//!   （乱序到达也行），ETag 与 PUT 耗时 / 失败次数经 `progress.parts` 成批回报。引擎对 BT 预分配整盘文件并在
//!   完成时校验与搬移，已上传部分不能在引擎之下被抽走，所以 BT 仍是整文件落盘：登记文件时按待取大小整任务向
//!   账本预留，任务收尾（引擎任务与目录都清掉）之后才归还。
//!
//! 租约里已在服务端落定的文件（`done`）不下载、不上传，也不进 `complete`：
//! - 全部文件都已落定：不建引擎任务，直接发空清单的 `complete`；
//! - 种子来源：只让引擎选取未落定的文件；
//! - 磁力来源：元数据到手前不知道文件序号，引擎仍会取全部文件（只是不再上传已落定的文件）。
//!
//! 收尾的 `complete` 只带 `{idx, size}`：内容哈希由服务端从对象存储读回后权威计算，节点不上报任何哈希。
//!
//! 每个租约任务一个独占目录，`complete` / `fail` / 取消 / 租约丢失后整目录连同引擎任务一起删除。运行中剩余
//! 物理空间低于 [`DISK_FLOOR`] 同样失败（账本只管本进程的预留，管不到别的进程占的盘）。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxdown_engine::bt_task_files::{TorrentLayout, layout_from_torrent_bytes};
use fluxdown_engine::download_manager::NewTaskSpec;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::api::{ApiError, NodeClient};
use crate::engine_host::EngineHost;
use crate::http_source::{NetClass, SEGMENTED_UNSUPPORTED, classify_text, is_segmented_url};
use crate::ledger::{DiskLedger, Reservation, ReserveError};
use crate::parts::{self, Coverage};
use crate::socks::SocksEgress;
use crate::source::{BtSource, FileLayout, RunState, Snapshot, SourceError};
use crate::sysinfo::disk_free_checked;
use crate::uploader::{PartJob, PartUploaded, UploadError, Uploader};
use crate::wire::{
    CompleteFile, CompleteRequest, Empty, FailRequest, FileEntry, LeasedFile, LeasedTask,
    PartEntry, ProgressRequest, ProgressResponse, SourceKind,
};

pub(crate) const TICK: Duration = Duration::from_millis(500);
const PROGRESS_EVERY: Duration = Duration::from_secs(10);
const PROGRESS_RETRY: Duration = Duration::from_secs(5);
const EARLY_REPORT_GAP: Duration = Duration::from_secs(2);
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_INFLIGHT_PARTS: usize = 32;
const MAX_PENDING_PARTS: usize = 8;
const MAX_TORRENT_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const DISK_CHECK_EVERY_TICKS: u32 = 20;
/// 文件清单登记请求体上限：与 FluxCloud 节点 API 的 4 MiB 上限（`MAX_NODE_BODY_BYTES`）对齐，留 4 KiB 余量。
const MAX_REGISTER_BODY_BYTES: usize = 4 * 1024 * 1024 - 4 * 1024;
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
    pub host: Arc<EngineHost>,
    pub uploader: Uploader,
    pub socks: Arc<SocksEgress>,
    /// 节点磁盘账本（全部任务共享）。
    pub ledger: DiskLedger,
    /// HTTP 来源用的客户端：经本机 SOCKS 出口（连接期校验逐跳生效），见 [`crate::http_source::build_client`]。
    pub source_http: reqwest::Client,
    /// 分片大小公式的下限；生产恒为 [`parts::MIN_PART_BYTES`]（与 FluxCloud 同一个公式）。
    pub min_part_bytes: u64,
    pub cancel: CancellationToken,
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

/// 把租约里的来源翻译成引擎建任务参数。
pub struct Prepared {
    pub spec: NewTaskSpec,
    /// 分轨来源的音频地址（只有 HTTP 来源可能有，已校验为带主机的 http(s) 地址）。
    pub audio_url: Option<String>,
    pub torrent_bytes: Option<Vec<u8>>,
    /// 种子来源的文件布局（`prepare` 已经解析过）；HTTP / 磁力来源为 `None`。
    pub torrent_layout: Option<TorrentLayout>,
    pub magnet: Option<String>,
}

impl Prepared {
    #[must_use]
    pub fn is_bt(&self) -> bool {
        self.torrent_bytes.is_some() || self.magnet.is_some()
    }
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
/// 来源不合法（协议不是 http(s) / magnet、种子无法解析等），或是 HLS / DASH 分段清单。
pub fn prepare(task: &LeasedTask, save_dir: &Path) -> Result<Prepared, PrepareError> {
    let mut spec = NewTaskSpec {
        save_dir: save_dir.to_string_lossy().into_owned(),
        unattended_selection: true,
        ..NewTaskSpec::default()
    };
    match task.source.kind {
        SourceKind::Http => {
            let text = task.source.url.as_deref().unwrap_or_default();
            let parsed = parse_http_source(text, "来源")?;
            let audio_url = match task.source.audio_url.as_deref() {
                Some(audio) => Some(String::from(parse_http_source(audio, "音频来源")?)),
                None => None,
            };
            spec.url = parsed.into();
            Ok(Prepared {
                spec,
                audio_url,
                torrent_bytes: None,
                torrent_layout: None,
                magnet: None,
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
            spec.url = text.to_owned();
            Ok(Prepared {
                spec,
                audio_url: None,
                torrent_bytes: None,
                torrent_layout: None,
                magnet: Some(text.to_owned()),
            })
        }
        SourceKind::Torrent => {
            let encoded = task.source.torrent_base64.as_deref().unwrap_or_default();
            let bytes = STANDARD
                .decode(encoded.trim())
                .map_err(|error| format!("种子 base64 无效: {error}"))?;
            if bytes.is_empty() || bytes.len() > MAX_TORRENT_BYTES {
                return Err("种子为空或超过 8 MiB".into());
            }
            let layout = layout_from_torrent_bytes(&bytes).ok_or("种子无法解析")?;
            if let Some(selected) = remaining_file_indices(&task.files, &layout) {
                // 已落定的文件不再取：显式选择其余文件（非无人值守路径，引擎按预选直接开始，不弹选择框）。
                spec.selected_file_indices = selected;
                spec.unattended_selection = false;
            }
            spec.torrent_file_bytes.clone_from(&bytes);
            Ok(Prepared {
                spec,
                audio_url: None,
                torrent_bytes: Some(bytes),
                torrent_layout: Some(layout),
                magnet: None,
            })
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

/// 运行一个取源任务直到结束，并在结束后清理引擎任务、本地目录与账本预留。
pub async fn run_fetch(env: TaskEnv, leased: LeasedTask) {
    let save_dir = env.host.task_dir(&leased.task_id);
    let mut engine_id: Option<String> = None;
    let mut held: Option<Reservation> = None;
    let outcome = drive(&env, &leased, &save_dir, &mut engine_id, &mut held).await;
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
    cleanup(&env, engine_id, &save_dir).await;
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

pub(crate) async fn cleanup(env: &TaskEnv, engine_id: Option<String>, save_dir: &Path) {
    if let Some(id) = engine_id {
        for attempt in 1..=3 {
            match env.host.remove(&id).await {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(task = %id, attempt, %error, "engine task removal failed");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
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
    engine_id: &mut Option<String>,
    held: &mut Option<Reservation>,
) -> Result<(), Stop> {
    // 全部文件都已在服务端落定（`done`，或每个分片服务端都已有；上一个节点已传完、只差收尾）：不取源、
    // 不建引擎任务，直接收尾。
    if let Some(files) = settled_complete_files(&leased.files, env.min_part_bytes) {
        return send_complete(&env.client, &leased.task_id, leased.lease_epoch, &files).await;
    }
    let prepared = prepare(leased, save_dir).map_err(PrepareError::into_stop)?;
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

    if !prepared.is_bt() {
        return crate::relay::run(env, leased, prepared.spec.url, prepared.audio_url, save_dir)
            .await;
    }

    // 磁力来源在元数据到手前不知道文件序号，引擎会取全部文件，已落定的也占盘。
    let fetches_done_files = prepared.magnet.is_some();
    let torrent_bytes = prepared.torrent_bytes.clone();
    let magnet = prepared.magnet.clone();
    let mut reporter = Reporter::new(Arc::clone(&env.client), &leased.task_id, leased.lease_epoch);
    // 种子来源的文件布局此刻就知道：在引擎写下第一个字节之前先等到账本放得下整任务要写盘的字节
    // （等待期间继续续租；等满 `LEDGER_WAIT_MAX` 以可重试的 `disk_busy` 放弃）。引擎因此从不写没有记账的字节。
    // 磁力来源要等元数据到手才知道布局，见 `Run::reserve_disk`。
    if let Some(layout) = &prepared.torrent_layout {
        let bytes = torrent_disk_bytes(layout, &leased.files);
        let (bytes_done, bytes_total) = lease_progress(leased, env.min_part_bytes);
        let reservation = wait_ledger(
            env.ledger.reserve(bytes, &env.cancel),
            LEDGER_WAIT_PACING,
            &mut reporter,
            bytes_done,
            bytes_total,
        )
        .await?;
        *held = Some(reservation);
    }
    let id = env
        .host
        .create(prepared.spec)
        .await
        .map_err(|error| Stop::fail("source_invalid", error.to_string(), false))?;
    *engine_id = Some(id.clone());

    let source = BtSource::new(
        env.host.db().clone(),
        id,
        save_dir.to_path_buf(),
        env.host.engine_dir(),
        torrent_bytes,
        magnet.as_deref(),
    );
    let mut run = Run::new(
        env,
        leased,
        source,
        save_dir.to_path_buf(),
        held,
        fetches_done_files,
        reporter,
    );
    let outcome = run.run().await;
    // 失败退出前把已经传完的分片登记再报一次，下一个节点续租时不必重传；租约丢失 / 被取消时没有可回报的对象。
    if matches!(outcome, Err(Stop::Fail { .. })) {
        run.flush_before_fail().await;
    }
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

struct FileState {
    size: u64,
    /// 该文件的分片大小（租约下发值，缺省按公式）。
    part_bytes: u64,
    /// 服务端已把该文件落定：不下载、不上传、不进 `complete`。
    done: bool,
    /// 之前的租约已经传好的分片（服务端有）。
    skip: BTreeSet<u32>,
    uploaded: BTreeSet<u32>,
    inflight: BTreeSet<u32>,
}

impl FileState {
    fn new(size: u64, part_bytes: u64, skip: BTreeSet<u32>, done: bool) -> Self {
        Self {
            size,
            part_bytes,
            done,
            skip,
            uploaded: BTreeSet::new(),
            inflight: BTreeSet::new(),
        }
    }

    fn is_done(&self, number: u32) -> bool {
        self.skip.contains(&number) || self.uploaded.contains(&number)
    }

    /// 空文件没有分片，这里恒为真。
    fn all_parts_done(&self) -> bool {
        self.inflight.is_empty()
            && (1..=parts::part_count(self.size, self.part_bytes))
                .all(|number| self.is_done(number))
    }

    /// 该文件在本次租约里已经没有要做的事：服务端已落定，或所有分片都已上传。
    fn settled(&self) -> bool {
        self.done || self.all_parts_done()
    }
}

struct UploadDone {
    idx: u32,
    number: u32,
    size: u64,
    result: Result<PartUploaded, UploadError>,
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
}

impl Reporter {
    pub(crate) fn new(client: Arc<NodeClient>, task_id: &str, epoch: i64) -> Self {
        let now = Instant::now();
        Self {
            client,
            task_id: task_id.to_owned(),
            epoch,
            pending_parts: Vec::new(),
            next_progress: now + PROGRESS_EVERY,
            last_report: now,
        }
    }

    /// 刚发过别的请求（登记）：下一次例行回报从现在起算。
    fn postpone(&mut self) {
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

/// BT 任务上报给服务端的进度：`base`（引擎不会再取的、服务端已落定的文件字节）+ 引擎自己的增量，租约内单调。
///
/// 服务端领取任务时把进度重置为本租约的基线（已落定文件 + 已登记分片），引擎的计数从 0 起、且（种子来源）只含
/// 还要取的文件，直接上报会让进度从基线之下起步、回队后冻结；`floor` 是租约基线，上报值不低于它，也不会随引擎
/// 重新校验 / 重试而回退。
struct BtProgress {
    base: u64,
    high: u64,
}

impl BtProgress {
    fn new(base: u64, floor: u64) -> Self {
        Self { base, high: floor }
    }

    /// 引擎当前已完成的字节 -> 上报值；`total` 是已登记的文件总大小（没登记前为 `None`），上报值不超过它。
    fn observe(&mut self, engine_done: u64, total: Option<u64>) -> u64 {
        let mut now = self.base.saturating_add(engine_done);
        if let Some(total) = total {
            now = now.min(total);
        }
        self.high = self.high.max(now);
        self.high
    }
}

/// 文件清单已登记时的总大小（Σ 各文件大小）；还没登记（磁力来源的元数据没到）为 `None`。
fn registered_total(registered: bool, files: &BTreeMap<u32, FileState>) -> Option<u64> {
    registered.then(|| {
        files
            .values()
            .fold(0u64, |sum, file| sum.saturating_add(file.size))
    })
}

struct Run<'a> {
    env: &'a TaskEnv,
    task_id: String,
    epoch: i64,
    source: BtSource,
    save_dir: PathBuf,
    registered: bool,
    /// 续传租约带来的文件清单，等第一次快照时与引擎实际清单核对。
    verify: Option<Vec<LeasedFile>>,
    files: BTreeMap<u32, FileState>,
    located: HashMap<u32, PathBuf>,
    reporter: Reporter,
    uploads: JoinSet<UploadDone>,
    inflight_total: usize,
    /// 整任务的账本预留：放在调用方手里，任务目录清完才归还。
    held: &'a mut Option<Reservation>,
    /// 引擎会连已落定的文件一起取（磁力来源），预留时要算上。
    fetches_done_files: bool,
    last_activity: Instant,
    last_bytes: u64,
    ticks: u32,
    progress: BtProgress,
}

impl<'a> Run<'a> {
    fn new(
        env: &'a TaskEnv,
        leased: &LeasedTask,
        source: BtSource,
        save_dir: PathBuf,
        held: &'a mut Option<Reservation>,
        fetches_done_files: bool,
        reporter: Reporter,
    ) -> Self {
        let mut files = BTreeMap::new();
        let mut registered = false;
        let mut verify = None;
        if !leased.files.is_empty() {
            registered = true;
            for file in &leased.files {
                files.insert(
                    file.idx,
                    FileState::new(
                        file.size,
                        parts::effective_part_bytes(file.part_bytes, file.size, env.min_part_bytes),
                        file.done_parts.iter().copied().collect(),
                        file.done,
                    ),
                );
            }
            verify = Some(leased.files.clone());
        }
        // 种子来源的引擎只取未落定的文件，其增量要加上已落定文件的字节；磁力来源的引擎连已落定的文件一起取，
        // 增量里已经包含它们。
        let base = if fetches_done_files {
            0
        } else {
            leased
                .files
                .iter()
                .filter(|file| file.done)
                .fold(0u64, |sum, file| sum.saturating_add(file.size))
        };
        let floor = lease_progress(leased, env.min_part_bytes).0;
        Self {
            env,
            task_id: leased.task_id.clone(),
            epoch: leased.lease_epoch,
            source,
            save_dir,
            registered,
            verify,
            files,
            located: HashMap::new(),
            reporter,
            uploads: JoinSet::new(),
            inflight_total: 0,
            held,
            fetches_done_files,
            last_activity: Instant::now(),
            last_bytes: 0,
            ticks: 0,
            progress: BtProgress::new(base, floor),
        }
    }

    /// 文件清单已登记的总大小；清单还没登记（磁力来源的元数据没到）前为 `None`，此时不上报 `bytesTotal`。
    fn registered_total(&self) -> Option<u64> {
        registered_total(self.registered, &self.files)
    }

    /// 本次要上报的（已完成字节, 总字节）。
    fn progress_of(&mut self, snapshot: &Snapshot) -> (u64, Option<u64>) {
        let total = self.registered_total();
        (self.progress.observe(snapshot.bytes_done, total), total)
    }

    /// 任务失败、正要上报失败前：把已上传分片的登记尽力再报一次（不改变原来的失败）。
    async fn flush_before_fail(&mut self) {
        let bytes_done = self.progress.high;
        let bytes_total = self.registered_total();
        self.reporter
            .flush_before_fail(bytes_done, bytes_total)
            .await;
    }

    async fn run(&mut self) -> Result<(), Stop> {
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut source_errors = 0u32;
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                () = self.env.cancel.cancelled() => return Err(Stop::Canceled),
            }
            self.ticks = self.ticks.wrapping_add(1);
            self.drain_uploads()?;

            let snapshot = match self.source.snapshot().await {
                Ok(snapshot) => {
                    source_errors = 0;
                    snapshot
                }
                Err(SourceError::UnsafePath(path)) => {
                    return Err(Stop::fail(
                        "source_invalid",
                        format!("来源包含不安全的路径: {path}"),
                        false,
                    ));
                }
                Err(error) => {
                    source_errors += 1;
                    tracing::warn!(task = %self.task_id, %error, "engine snapshot failed");
                    if source_errors >= 20 {
                        return Err(Stop::fail("engine_state", error.to_string(), true));
                    }
                    continue;
                }
            };
            match &snapshot.state {
                RunState::Failed(message) => {
                    return Err(Stop::fail("fetch_failed", message.clone(), true));
                }
                RunState::Missing => {
                    return Err(Stop::fail("engine_lost", "引擎里找不到该任务", true));
                }
                RunState::Running | RunState::Completed => {}
            }
            if snapshot.bytes_done > self.last_bytes {
                self.last_bytes = snapshot.bytes_done;
                self.last_activity = Instant::now();
            }

            if let Some(layout) = &snapshot.files {
                self.ensure_registered(layout, &snapshot).await?;
            }
            if self.registered
                && let Some(layout) = &snapshot.files
            {
                self.advance(layout, &snapshot.coverage).await;
            }
            let (bytes_done, bytes_total) = self.progress_of(&snapshot);
            self.reporter.maybe_report(bytes_done, bytes_total).await?;

            if snapshot.state == RunState::Completed && self.registered && self.finished() {
                self.reporter.flush(bytes_done, bytes_total).await?;
                return self.complete().await;
            }
            self.guard(&snapshot).await?;
        }
    }

    fn drain_uploads(&mut self) -> Result<(), Stop> {
        while let Some(joined) = self.uploads.try_join_next() {
            let done = joined.map_err(|error| {
                Stop::fail("internal", format!("上传任务异常退出: {error}"), true)
            })?;
            self.inflight_total = self.inflight_total.saturating_sub(1);
            let Some(file) = self.files.get_mut(&done.idx) else {
                continue;
            };
            file.inflight.remove(&done.number);
            match done.result {
                Ok(uploaded) => {
                    file.uploaded.insert(done.number);
                    self.reporter.pending_parts.push(PartEntry {
                        idx: done.idx,
                        number: done.number,
                        etag: uploaded.etag,
                        size: done.size,
                        elapsed_ms: Some(uploaded.elapsed_ms),
                        failures: (uploaded.failures > 0).then_some(uploaded.failures),
                    });
                    self.last_activity = Instant::now();
                }
                Err(UploadError::Gone) => return Err(Stop::Gone),
                Err(UploadError::Canceled) => return Err(Stop::Canceled),
                Err(UploadError::Read(message)) => {
                    tracing::debug!(task = %self.task_id, %message, "part not readable yet, will retry");
                    self.located.remove(&done.idx);
                }
                // BT 分片没有接收哈希，上传器不会做这项检查；万一出现就当本地数据损坏处理。
                Err(UploadError::Mismatch) => {
                    return Err(Stop::fail(
                        "local_corruption",
                        format!("分片 {} 的上传流哈希校验失败", done.number),
                        true,
                    ));
                }
                Err(UploadError::Rejected(message)) => {
                    return Err(Stop::fail("upload_rejected", message, false));
                }
                Err(UploadError::Failed(message)) => {
                    return Err(Stop::fail("upload_failed", message, true));
                }
            }
        }
        Ok(())
    }

    /// 引擎要写盘的字节数：待取文件大小之和（磁力来源连已落定的一起算）。
    fn disk_bytes(&self, layout: &[FileLayout]) -> u64 {
        layout
            .iter()
            .filter(|file| {
                self.fetches_done_files
                    || !self.files.get(&file.idx).is_some_and(|state| state.done)
            })
            .map(|file| file.size)
            .sum()
    }

    /// 整任务向账本预留引擎要写盘的字节。
    ///
    /// - 种子来源在建引擎任务之前已经按种子布局预留过（`drive`）：这里只在引擎给出的待取文件比预留的多时补差额；
    /// - 超过账本总量不可重试（`exceeds_node_disk`）；
    /// - 此刻放不下（被别的任务占着）：先暂停引擎任务，再在账本的先来先服务队列里等空位（等待期间继续续租，
    ///   等满 [`LEDGER_WAIT_MAX`] 以可重试的 `disk_busy` 放弃），拿到后恢复引擎任务。
    ///
    /// 残余的少记窗口：磁力来源要等元数据到手才知道布局，从元数据到手到暂停生效之间引擎可能已经写了（预分配了）
    /// 一部分字节，这一小段窗口里账本短暂少记；物理空间不足由 [`DISK_FLOOR`] 守卫兜底。
    async fn reserve_disk(
        &mut self,
        layout: &[FileLayout],
        snapshot: &Snapshot,
    ) -> Result<(), Stop> {
        let bytes = self.disk_bytes(layout);
        let have = self.held.as_ref().map_or(0, Reservation::bytes);
        if bytes <= have {
            return Ok(());
        }
        let extra = bytes - have;
        let immediate = match self.held.as_mut() {
            Some(held) => held.try_grow(extra),
            None => match self.env.ledger.try_reserve(bytes) {
                Ok(reservation) => {
                    *self.held = Some(reservation);
                    Ok(())
                }
                Err(error) => Err(error),
            },
        };
        match immediate {
            Ok(()) => return Ok(()),
            Err(ReserveError::Busy { .. }) => {}
            Err(error) => return Err(reserve_stop(error)),
        }

        let env = self.env;
        let engine_id = self.source.task_id().to_owned();
        tracing::info!(task = %self.task_id, bytes, "node disk ledger busy; pausing the engine task until space frees up");
        env.host
            .pause(&engine_id)
            .await
            .map_err(|error| Stop::fail("engine_state", error.to_string(), true))?;
        let (bytes_done, bytes_total) = self.progress_of(snapshot);
        match self.held.as_mut() {
            Some(held) => {
                wait_ledger(
                    held.grow(extra, &env.cancel),
                    LEDGER_WAIT_PACING,
                    &mut self.reporter,
                    bytes_done,
                    bytes_total,
                )
                .await?;
            }
            None => {
                let reservation = wait_ledger(
                    env.ledger.reserve(bytes, &env.cancel),
                    LEDGER_WAIT_PACING,
                    &mut self.reporter,
                    bytes_done,
                    bytes_total,
                )
                .await?;
                *self.held = Some(reservation);
            }
        }
        env.host
            .resume(&engine_id)
            .await
            .map_err(|error| Stop::fail("engine_state", error.to_string(), true))?;
        self.last_activity = Instant::now();
        Ok(())
    }

    /// 文件清单首次可用：核对续传清单，或向服务端登记。
    async fn ensure_registered(
        &mut self,
        layout: &[FileLayout],
        snapshot: &Snapshot,
    ) -> Result<(), Stop> {
        if let Some(expected) = self.verify.take() {
            let same = expected.len() == layout.len()
                && expected.iter().all(|old| {
                    layout
                        .iter()
                        .any(|new| new.idx == old.idx && new.size == old.size)
                });
            if !same {
                return Err(Stop::fail(
                    "source_changed",
                    "来源文件与已登记的清单不一致",
                    false,
                ));
            }
            return self.reserve_disk(layout, snapshot).await;
        }
        if self.registered {
            return Ok(());
        }
        // 先预留再登记：账本放不下时不必让服务端记下一份注定做不完的清单。
        self.reserve_disk(layout, snapshot).await?;
        let total: u64 = layout.iter().map(|file| file.size).sum();
        let entries: Vec<FileEntry> = layout
            .iter()
            .map(|file| FileEntry {
                idx: file.idx,
                path: file.path.clone(),
                size: file.size,
                validator: None,
            })
            .collect();
        let bytes_done = self.progress.observe(snapshot.bytes_done, Some(total));
        let request = ProgressRequest {
            task_id: &self.task_id,
            lease_epoch: self.epoch,
            bytes_done,
            bytes_total: Some(total),
            files: Some(&entries),
            private: snapshot.private,
            parts: None,
        };
        // 节点 API 请求体上限 4 MiB：文件清单只能一次性登记，收尾的 `complete`（每个文件一条 `{idx, size}`）
        // 也是一个请求。两者任一超限的种子都无法在离线下载里处理，登记前就以不可重试失败，免得下完才发现。
        let encoded = serde_json::to_vec(&request).map_or(usize::MAX, |body| body.len());
        let complete_len = complete_body_len(&self.task_id, self.epoch, layout);
        if encoded > MAX_REGISTER_BODY_BYTES || complete_len > MAX_REGISTER_BODY_BYTES {
            return Err(Stop::fail(
                "too_many_files",
                format!(
                    "文件清单过大（{} 个文件），登记 {encoded} 字节、收尾 {complete_len} 字节，超出节点 API 请求体上限",
                    layout.len()
                ),
                false,
            ));
        }
        let response: ProgressResponse = self
            .env
            .client
            .post_retry("progress", &request, 4)
            .await
            .map_err(|error| api_stop("登记文件清单失败", error))?;
        if response.canceled {
            return Err(Stop::Canceled);
        }
        for file in layout {
            self.files.insert(
                file.idx,
                FileState::new(
                    file.size,
                    parts::part_bytes(file.size, self.env.min_part_bytes),
                    BTreeSet::new(),
                    false,
                ),
            );
        }
        self.registered = true;
        self.last_activity = Instant::now();
        self.reporter.postpone();
        Ok(())
    }

    /// 为已完整落盘的分片起上传。
    async fn advance(&mut self, layout: &[FileLayout], coverage: &[Coverage]) {
        for (file_layout, cover) in layout.iter().zip(coverage) {
            let idx = file_layout.idx;
            let (ready, part_bytes) = match self.files.get(&idx) {
                // 服务端已落定的文件：不上传。
                Some(state) if state.done => continue,
                Some(state) => (
                    parts::ready_parts(
                        cover,
                        state.size,
                        state.part_bytes,
                        |number| state.is_done(number),
                        |number| state.inflight.contains(&number),
                    ),
                    state.part_bytes,
                ),
                None => continue,
            };
            // 空文件没有分片（`ready` 恒空）：不签名、不上传，由服务端在收尾时直接落定。
            if ready.is_empty() {
                continue;
            }
            let path = match self.located.get(&idx) {
                Some(path) => path.clone(),
                None => {
                    let Some(found) = self.source.locate(idx).await else {
                        continue;
                    };
                    self.located.insert(idx, found.clone());
                    found
                }
            };
            for number in ready {
                if self.inflight_total >= MAX_INFLIGHT_PARTS {
                    return;
                }
                let (start, end) = parts::part_range(number, file_layout.size, part_bytes);
                self.spawn_upload(idx, number, path.clone(), start, end);
            }
        }
    }

    fn spawn_upload(&mut self, idx: u32, number: u32, path: PathBuf, start: u64, end: u64) {
        let Some(state) = self.files.get_mut(&idx) else {
            return;
        };
        state.inflight.insert(number);
        self.inflight_total += 1;
        let uploader = self.env.uploader.clone();
        let job = PartJob {
            task_id: self.task_id.clone(),
            lease_epoch: self.epoch,
            idx,
            number,
            path,
            start,
            end,
            expect_sha256: None,
        };
        self.uploads.spawn(async move {
            let result = uploader.upload(&job).await;
            UploadDone {
                idx,
                number,
                size: job.end - job.start,
                result,
            }
        });
    }

    /// 每个文件都已落定（服务端已有，或所有分片都已上传）。
    fn finished(&self) -> bool {
        !self.files.is_empty() && self.files.values().all(FileState::settled)
    }

    /// 收尾：把本次租约里取到的文件序号与大小交给服务端；服务端接受（202）后读回对象存储、算内容哈希并在
    /// 后台落定，worker 随即视为完成。服务端已落定的文件不再带上。
    async fn complete(&mut self) -> Result<(), Stop> {
        let files: Vec<CompleteFile> = self
            .files
            .iter()
            .filter(|(_, file)| !file.done)
            .map(|(idx, file)| CompleteFile {
                idx: *idx,
                size: file.size,
            })
            .collect();
        send_complete(&self.env.client, &self.task_id, self.epoch, &files).await
    }

    /// 终态文件大小须与登记值一致；停滞与磁盘空间守卫。
    async fn guard(&mut self, snapshot: &Snapshot) -> Result<(), Stop> {
        if snapshot.state == RunState::Completed
            && self.registered
            && let Some(layout) = &snapshot.files
        {
            let drifted = layout.iter().any(|file| {
                self.files
                    .get(&file.idx)
                    .is_some_and(|state| state.size != file.size)
            });
            if drifted {
                return Err(Stop::fail(
                    "size_mismatch",
                    "下载完成的文件大小与登记值不一致",
                    false,
                ));
            }
        }
        // 上传在途（可能排着全局 PUT 并发名额、也可能在慢速 PUT 里）不算停滞：PUT 自己有超时。
        if self.inflight_total > 0 {
            self.last_activity = Instant::now();
        }
        if self.last_activity.elapsed() > STALL_TIMEOUT {
            return Err(Stop::fail("stalled", "长时间没有任何进展", false));
        }
        if self.ticks.is_multiple_of(DISK_CHECK_EVERY_TICKS)
            && snapshot.state == RunState::Running
            && let Some(free) = disk_free_checked(&self.save_dir).await
            && free < DISK_FLOOR
        {
            return Err(Stop::fail(
                "disk_full",
                format!("节点剩余空间仅 {free} 字节"),
                true,
            ));
        }
        Ok(())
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
fn lease_progress(leased: &LeasedTask, floor: u64) -> (u64, Option<u64>) {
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
    (done.min(total), Some(total))
}

/// 种子来源整任务要写盘的字节数：非 padding、且服务端尚未落定的文件大小之和（引擎只取这些文件）。
fn torrent_disk_bytes(layout: &TorrentLayout, files: &[LeasedFile]) -> u64 {
    let done: BTreeSet<u32> = files
        .iter()
        .filter(|file| file.done)
        .map(|file| file.idx)
        .collect();
    layout
        .files
        .iter()
        .enumerate()
        .filter(|(_, file)| !file.padding)
        .filter(|(index, _)| !u32::try_from(*index).is_ok_and(|idx| done.contains(&idx)))
        .fold(0u64, |sum, (_, file)| sum.saturating_add(file.size))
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

fn json_len(value: &impl serde::Serialize) -> usize {
    let mut counter = ByteCounter(0);
    match serde_json::to_writer(&mut counter, value) {
        Ok(()) => counter.0,
        Err(_) => usize::MAX,
    }
}

/// 收尾 `complete` 请求体的字节数（每个文件一条 `{idx, size}`，上界按全部文件都要带计）。
fn complete_body_len(task_id: &str, lease_epoch: i64, layout: &[FileLayout]) -> usize {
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

/// 种子里尚未在服务端落定的（非 padding）文件序号，作为引擎的文件预选；没有落定文件、
/// 或剩余为空（调用方应直接收尾）时返回 `None`。
fn remaining_file_indices(files: &[LeasedFile], layout: &TorrentLayout) -> Option<Vec<i32>> {
    if !files.iter().any(|file| file.done) {
        return None;
    }
    let done: BTreeSet<u32> = files
        .iter()
        .filter(|file| file.done)
        .map(|file| file.idx)
        .collect();
    let remaining: Vec<i32> = layout
        .files
        .iter()
        .enumerate()
        .filter(|(_, file)| !file.padding)
        .filter_map(|(index, _)| {
            let idx = u32::try_from(index).ok()?;
            if done.contains(&idx) {
                return None;
            }
            i32::try_from(index).ok()
        })
        .collect();
    (!remaining.is_empty()).then_some(remaining)
}

#[cfg(test)]
mod tests {
    use fluxdown_engine::bt_task_files::TorrentFileFact;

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

    fn fact(size: u64, padding: bool) -> TorrentFileFact {
        TorrentFileFact {
            path: "x".to_owned(),
            size,
            offset: 0,
            padding,
        }
    }

    fn layout(files: Vec<TorrentFileFact>) -> TorrentLayout {
        TorrentLayout {
            info_hash: "ab".repeat(20),
            piece_length: 16,
            private: false,
            files,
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
            let error = prepare(&http_task(url, None), Path::new("")).err();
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
            assert!(
                prepare(&http_task(url, None), Path::new("")).is_ok(),
                "{url}"
            );
        }
        // 音频地址同样检查。
        let error = prepare(
            &http_task("https://e.test/v.mp4", Some("https://e.test/a.mpd")),
            Path::new(""),
        )
        .err();
        assert_eq!(error, Some(PrepareError::Segmented));
    }

    #[test]
    fn prepare_carries_a_valid_audio_url_and_rejects_a_bad_one() {
        let prepared = prepare(
            &http_task("https://e.test/v.mp4", Some(" https://e.test/a.m4a ")),
            Path::new(""),
        )
        .unwrap();
        assert_eq!(prepared.audio_url.as_deref(), Some("https://e.test/a.m4a"));
        assert!(!prepared.is_bt());
        let plain = prepare(&http_task("https://e.test/v.mp4", None), Path::new("")).unwrap();
        assert_eq!(plain.audio_url, None);
        for bad in ["ftp://e.test/a.m4a", "not a url", "magnet:?xt=urn:btih:abc"] {
            let error = prepare(&http_task("https://e.test/v.mp4", Some(bad)), Path::new("")).err();
            assert!(matches!(error, Some(PrepareError::Invalid(_))), "{bad}");
        }
    }

    #[test]
    fn bt_progress_adds_the_settled_base_and_never_goes_backwards() {
        // 租约基线 60（已落定文件 + 已登记分片），引擎不会再取的已落定文件占 50。
        let mut progress = BtProgress::new(50, 60);
        // 引擎刚起步（计数从 0 起）：上报值从租约基线起步，不低于它。
        assert_eq!(progress.observe(0, Some(200)), 60);
        // 引擎增量要加上已落定文件的字节。
        assert_eq!(progress.observe(30, Some(200)), 80);
        // 引擎重新校验 / 重试让计数回退：租约内单调，不回退。
        assert_eq!(progress.observe(5, Some(200)), 80);
        assert_eq!(progress.observe(100, Some(200)), 150);
        // 不超过已登记的总大小。
        assert_eq!(progress.observe(900, Some(200)), 200);
        // 磁力来源：引擎连已落定的一起取，基数为 0。
        let mut magnet = BtProgress::new(0, 0);
        assert_eq!(magnet.observe(70, None), 70);
    }

    #[test]
    fn bt_total_is_withheld_until_the_file_list_is_registered() {
        let mut files = BTreeMap::new();
        files.insert(0, FileState::new(10, 4, BTreeSet::new(), false));
        files.insert(2, FileState::new(30, 4, BTreeSet::new(), true));
        assert_eq!(registered_total(false, &files), None);
        assert_eq!(registered_total(true, &files), Some(40));
        assert_eq!(registered_total(true, &BTreeMap::new()), Some(0));
    }

    #[test]
    fn done_files_are_deselected_in_the_engine_but_padding_never_is() {
        // 种子文件序号：0 普通、1 padding、2 普通（已落定）、3 普通。
        let layout = layout(vec![
            fact(5, false),
            fact(3, true),
            fact(7, false),
            fact(9, false),
        ]);
        let files = [leased(0, 5, false), leased(2, 7, true), leased(3, 9, false)];
        assert_eq!(remaining_file_indices(&files, &layout), Some(vec![0, 3]));
    }

    #[test]
    fn selection_is_left_alone_without_done_files_or_when_nothing_remains() {
        let layout = layout(vec![fact(5, false), fact(7, false)]);
        assert_eq!(
            remaining_file_indices(&[leased(0, 5, false), leased(1, 7, false)], &layout),
            None
        );
        assert_eq!(
            remaining_file_indices(&[leased(0, 5, true), leased(1, 7, true)], &layout),
            None
        );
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

    #[test]
    fn settled_files_cover_done_and_fully_uploaded_ones() {
        let mut file = FileState::new(
            40 * 1024 * 1024,
            parts::MIN_PART_BYTES,
            BTreeSet::new(),
            false,
        );
        assert!(!file.settled(), "分片还没传完");
        file.uploaded.extend([1, 2, 3]);
        assert!(file.settled());
        file.inflight.insert(3);
        assert!(!file.settled(), "还有分片在传输中");
        let done = FileState::new(
            40 * 1024 * 1024,
            parts::MIN_PART_BYTES,
            BTreeSet::new(),
            true,
        );
        assert!(done.settled());
        // 空文件没有分片：恒为落定，由服务端在收尾时直接落定。
        let empty = FileState::new(0, parts::MIN_PART_BYTES, BTreeSet::new(), false);
        assert!(empty.settled());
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
    }

    #[test]
    fn torrent_ledger_bytes_skip_padding_and_settled_files() {
        let layout = layout(vec![
            fact(5, false),
            fact(3, true),
            fact(7, false),
            fact(9, false),
        ]);
        let files = [leased(2, 7, true)];
        assert_eq!(torrent_disk_bytes(&layout, &files), 14);
        assert_eq!(torrent_disk_bytes(&layout, &[]), 21);
    }

    fn test_reporter() -> Reporter {
        let policy = Arc::new(
            crate::ssrf::Policy::new(&[], &["127.0.0.0/8".to_owned()], Vec::new()).unwrap(),
        );
        let client =
            Arc::new(NodeClient::new(&["http://127.0.0.1:9".to_owned()], policy, None).unwrap());
        Reporter::new(client, "task", 1)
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
