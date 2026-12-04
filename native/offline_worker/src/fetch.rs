//! 取源任务（`mode = "fetch"`）：建引擎任务 -> 登记文件 -> 边下边传 -> 汇总 sha256 -> `complete` / `fail`。
//!
//! 取源与上传解耦：每 500ms 读一次引擎状态快照（[`crate::source`]），凡是字节已全部落盘的分片
//! （每个文件的分片大小见 [`crate::parts::part_bytes`]，租约里的 `partBytes` 优先）就立即起一个上传
//! （HTTP 顺序、BT 乱序都一样），ETag 与 PUT 耗时 / 失败次数经 `progress.parts` 成批回报。
//!
//! 租约里已在服务端落定的文件（`done`）不下载、不哈希、不上传，也不进 `complete`：
//! - 全部文件都已落定：不建引擎任务，直接发空清单的 `complete`；
//! - 种子来源：只让引擎选取未落定的文件；
//! - 磁力来源：元数据到手前不知道文件序号，引擎仍会取全部文件（只是不再哈希 / 上传已落定的文件）。
//!
//! 本地磁盘窗口的实际策略：
//! - 每个租约任务一个独占目录，`complete` / `fail` / 取消 / 租约丢失后整目录连同引擎任务一起删除；
//! - 引擎对 HTTP 预分配终态大小的临时文件、对 BT 预分配整盘文件并在完成时校验与搬移，已上传部分不能
//!   在引擎之下被抽走，所以不做「边传边删」；单任务占用 = 待取文件大小之和，没有更小的窗口可用；
//! - 登记文件时按声明大小检查剩余空间（不足即以可重试的 `disk_full` 失败，换节点），运行中剩余空间低于
//!   下限同样失败；lease 前由 worker 保证空闲盘大于保留量；
//! - 上传内存另算：全节点同时在途的分片字节不超过 `MAX_CONCURRENT_PUTS × 16 MiB`（见 [`crate::uploader`]）。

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
use crate::fileio::PrefixHasher;
use crate::parts::{self, Coverage};
use crate::socks::SocksEgress;
use crate::source::{BtSource, FileLayout, HttpSource, RunState, Snapshot, Source, SourceError};
use crate::sysinfo::disk_free_checked;
use crate::uploader::{PartJob, PartUploaded, UploadError, Uploader};
use crate::wire::{
    CompleteRequest, Empty, FailRequest, FileDigest, FileEntry, LeasedFile, LeasedTask, PartEntry,
    ProgressRequest, ProgressResponse, SourceKind,
};

const TICK: Duration = Duration::from_millis(500);
const PROGRESS_EVERY: Duration = Duration::from_secs(10);
const PROGRESS_RETRY: Duration = Duration::from_secs(5);
const EARLY_REPORT_GAP: Duration = Duration::from_secs(2);
const STALL_TIMEOUT: Duration = Duration::from_secs(600);
const HASH_STEP: u64 = 256 * 1024 * 1024;
const MAX_INFLIGHT_PARTS: usize = 32;
const MAX_PENDING_PARTS: usize = 8;
const MAX_TORRENT_BYTES: usize = 8 * 1024 * 1024;
const DISK_CHECK_EVERY_TICKS: u32 = 20;
/// 文件清单登记请求体上限：与 FluxCloud 节点 API 的 4 MiB 上限（`MAX_NODE_BODY_BYTES`）对齐，留 4 KiB 余量。
const MAX_REGISTER_BODY_BYTES: usize = 4 * 1024 * 1024 - 4 * 1024;
/// 登记文件时要求剩余空间至少比声明大小多出这么多。
pub const DISK_RESERVE: u64 = 2 * 1024 * 1024 * 1024;
/// 运行中剩余空间的下限。
pub const DISK_FLOOR: u64 = 256 * 1024 * 1024;

/// 一个租约任务运行所需的共享句柄。
#[derive(Clone)]
pub struct TaskEnv {
    pub client: Arc<NodeClient>,
    pub host: Arc<EngineHost>,
    pub uploader: Uploader,
    pub socks: Arc<SocksEgress>,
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
    },
}

impl Stop {
    fn fail(code: &'static str, message: impl Into<String>, retryable: bool) -> Self {
        Self::Fail {
            code,
            message: message.into(),
            retryable,
        }
    }
}

/// 节点 API 错误 -> 任务停止原因：租约丢失 / 节点无效放弃任务；422 与其它不可重试的 4xx 不换节点重试。
fn api_stop(context: &str, error: ApiError) -> Stop {
    match error {
        ApiError::LeaseLost | ApiError::Unauthorized => Stop::Gone,
        ApiError::Validation(_) | ApiError::Rejected { .. } => {
            Stop::fail("node_api_rejected", format!("{context}: {error}"), false)
        }
        other => Stop::fail("node_api", format!("{context}: {other}"), true),
    }
}

/// 把租约里的来源翻译成引擎建任务参数。
pub struct Prepared {
    pub spec: NewTaskSpec,
    pub torrent_bytes: Option<Vec<u8>>,
    pub magnet: Option<String>,
}

impl Prepared {
    #[must_use]
    pub fn is_bt(&self) -> bool {
        self.torrent_bytes.is_some() || self.magnet.is_some()
    }
}

/// # Errors
/// 来源不合法（协议不是 http(s) / magnet、种子无法解析等）。
pub fn prepare(task: &LeasedTask, save_dir: &Path) -> Result<Prepared, String> {
    let mut spec = NewTaskSpec {
        save_dir: save_dir.to_string_lossy().into_owned(),
        unattended_selection: true,
        ..NewTaskSpec::default()
    };
    match task.source.kind {
        SourceKind::Http => {
            let text = task.source.url.as_deref().unwrap_or_default().trim();
            let parsed = url::Url::parse(text).map_err(|error| format!("来源地址无效: {error}"))?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
                return Err("HTTP 来源只接受带主机的 http(s) 地址".to_owned());
            }
            spec.url = parsed.into();
            Ok(Prepared {
                spec,
                torrent_bytes: None,
                magnet: None,
            })
        }
        SourceKind::Magnet => {
            let text = task.source.url.as_deref().unwrap_or_default().trim();
            if !text
                .get(..7)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("magnet:"))
            {
                return Err("磁力来源必须以 magnet: 开头".to_owned());
            }
            spec.url = text.to_owned();
            Ok(Prepared {
                spec,
                torrent_bytes: None,
                magnet: Some(text.to_owned()),
            })
        }
        SourceKind::Torrent => {
            let encoded = task.source.torrent_base64.as_deref().unwrap_or_default();
            let bytes = STANDARD
                .decode(encoded.trim())
                .map_err(|error| format!("种子 base64 无效: {error}"))?;
            if bytes.is_empty() || bytes.len() > MAX_TORRENT_BYTES {
                return Err("种子为空或超过 8 MiB".to_owned());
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
                torrent_bytes: Some(bytes),
                magnet: None,
            })
        }
    }
}

/// 引擎报错文本 -> (失败码, 是否值得换节点重试)。
#[must_use]
pub fn classify_engine_error(message: &str, blocked: bool) -> (&'static str, bool) {
    let lower = message.to_ascii_lowercase();
    if blocked {
        return ("source_blocked", false);
    }
    if lower.contains("no space left") || lower.contains("disk full") || lower.contains("enospc") {
        return ("disk_full", true);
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
        return ("source_unavailable", false);
    }
    ("fetch_failed", true)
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

/// 运行一个取源任务直到结束，并在结束后清理引擎任务与本地目录。
pub async fn run_fetch(env: TaskEnv, leased: LeasedTask) {
    let save_dir = env.host.task_dir(&leased.task_id);
    let mut engine_id: Option<String> = None;
    let denied_before = env.socks.denied_count();
    let outcome = drive(&env, &leased, &save_dir, &mut engine_id, denied_before).await;
    match outcome {
        Ok(()) => tracing::info!(task = %leased.task_id, "fetch task completed"),
        Err(Stop::Gone) => tracing::warn!(task = %leased.task_id, "lease lost, task abandoned"),
        Err(Stop::Canceled) => tracing::info!(task = %leased.task_id, "fetch task canceled"),
        Err(Stop::Fail {
            code,
            message,
            retryable,
        }) => {
            tracing::warn!(task = %leased.task_id, code, %message, retryable, "fetch task failed");
            report_fail(&env.client, &leased, code, &message, retryable).await;
        }
    }
    cleanup(&env, engine_id, &save_dir).await;
}

pub(crate) async fn report_fail(
    client: &NodeClient,
    leased: &LeasedTask,
    code: &str,
    message: &str,
    retryable: bool,
) {
    let request = FailRequest {
        task_id: &leased.task_id,
        lease_epoch: leased.lease_epoch,
        code,
        message,
        retryable,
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
    denied_before: u64,
) -> Result<(), Stop> {
    // 全部文件都已在服务端落定（上一个节点已传完、只差收尾）：不建引擎任务，直接收尾。
    if !leased.files.is_empty() && leased.files.iter().all(|file| file.done) {
        return send_complete(&env.client, &leased.task_id, leased.lease_epoch, &[]).await;
    }
    let prepared =
        prepare(leased, save_dir).map_err(|reason| Stop::fail("source_invalid", reason, false))?;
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

    let is_bt = prepared.is_bt();
    let torrent_bytes = prepared.torrent_bytes.clone();
    let magnet = prepared.magnet.clone();
    let id = env
        .host
        .create(prepared.spec)
        .await
        .map_err(|error| Stop::fail("source_invalid", error.to_string(), false))?;
    *engine_id = Some(id.clone());

    let source = if is_bt {
        Source::Bt(Box::new(BtSource::new(
            env.host.db().clone(),
            id,
            save_dir.to_path_buf(),
            env.host.engine_dir(),
            torrent_bytes,
            magnet.as_deref(),
        )))
    } else {
        Source::Http(HttpSource::new(
            env.host.db().clone(),
            id,
            save_dir.to_path_buf(),
        ))
    };
    let mut run = Run::new(env, leased, source, save_dir.to_path_buf());
    match run.run().await {
        Err(Stop::Fail {
            code: "fetch_failed",
            message,
            retryable,
        }) => {
            // 来源被连接期校验拦下的任务，换节点重试没有意义。BT 不适用：对端 / tracker 地址
            // 被拒是常态（对端列表里混有私网地址），不代表来源本身被拦。
            let blocked = !is_bt && env.socks.denied_count() > denied_before;
            let (code, retryable_by_class) = classify_engine_error(&message, blocked);
            Err(Stop::fail(
                code,
                humanize_egress_error(&message),
                retryable && retryable_by_class,
            ))
        }
        other => other,
    }
}

struct FileState {
    size: u64,
    /// 该文件的分片大小（租约下发值，缺省按公式）。
    part_bytes: u64,
    /// 服务端已把该文件落定：不下载、不哈希、不上传、不进 `complete`。
    done: bool,
    /// 之前的租约已经传好的分片（服务端有）。
    skip: BTreeSet<u32>,
    uploaded: BTreeSet<u32>,
    inflight: BTreeSet<u32>,
    hasher: PrefixHasher,
    digest: Option<String>,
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
            hasher: PrefixHasher::new(),
            digest: None,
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

    /// 该文件在本次租约里已经没有要做的事：服务端已落定，或已哈希完且分片全部上传。
    fn settled(&self) -> bool {
        self.done || (self.digest.is_some() && self.all_parts_done())
    }
}

struct UploadDone {
    idx: u32,
    number: u32,
    size: u64,
    result: Result<PartUploaded, UploadError>,
}

struct Run<'a> {
    env: &'a TaskEnv,
    task_id: String,
    epoch: i64,
    source: Source,
    save_dir: PathBuf,
    registered: bool,
    /// 续传租约带来的文件清单，等第一次快照时与引擎实际清单核对。
    verify: Option<Vec<LeasedFile>>,
    files: BTreeMap<u32, FileState>,
    located: HashMap<u32, PathBuf>,
    pending_parts: Vec<PartEntry>,
    uploads: JoinSet<UploadDone>,
    inflight_total: usize,
    next_progress: Instant,
    last_report: Instant,
    last_activity: Instant,
    last_bytes: u64,
    ticks: u32,
}

impl<'a> Run<'a> {
    fn new(env: &'a TaskEnv, leased: &LeasedTask, source: Source, save_dir: PathBuf) -> Self {
        let now = Instant::now();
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
                        parts::effective_part_bytes(file.part_bytes, file.size),
                        file.done_parts.iter().copied().collect(),
                        file.done,
                    ),
                );
            }
            verify = Some(leased.files.clone());
        }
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
            pending_parts: Vec::new(),
            uploads: JoinSet::new(),
            inflight_total: 0,
            next_progress: now + PROGRESS_EVERY,
            last_report: now,
            last_activity: now,
            last_bytes: 0,
            ticks: 0,
        }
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
            self.maybe_report(&snapshot, false).await?;

            if snapshot.state == RunState::Completed && self.registered && self.finished() {
                self.maybe_report(&snapshot, true).await?;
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
                    self.pending_parts.push(PartEntry {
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
            return Ok(());
        }
        if self.registered {
            return Ok(());
        }
        let total: u64 = layout.iter().map(|file| file.size).sum();
        if let Some(free) = disk_free_checked(&self.save_dir).await
            && total.saturating_add(DISK_RESERVE) > free
        {
            return Err(Stop::fail(
                "disk_full",
                format!("节点剩余空间 {free} 字节，不足以容纳 {total} 字节"),
                true,
            ));
        }
        let entries: Vec<FileEntry> = layout
            .iter()
            .map(|file| FileEntry {
                idx: file.idx,
                path: file.path.clone(),
                size: file.size,
            })
            .collect();
        let request = ProgressRequest {
            task_id: &self.task_id,
            lease_epoch: self.epoch,
            bytes_done: snapshot.bytes_done,
            bytes_total: Some(total),
            files: Some(&entries),
            private: snapshot.private,
            parts: None,
        };
        // 节点 API 请求体上限 4 MiB：文件清单只能一次性登记，收尾的 `complete`（每个文件一条 sha256）
        // 也是一个请求。两者任一超限的种子都无法在离线下载里处理，登记前就以不可重试失败，免得下完才发现。
        let encoded = serde_json::to_vec(&request).map_or(usize::MAX, |body| body.len());
        let complete_estimate = complete_body_estimate(&self.task_id, self.epoch, layout);
        if encoded > MAX_REGISTER_BODY_BYTES || complete_estimate > MAX_REGISTER_BODY_BYTES {
            return Err(Stop::fail(
                "too_many_files",
                format!(
                    "文件清单过大（{} 个文件），登记 {encoded} 字节、收尾 {complete_estimate} 字节，超出节点 API 请求体上限",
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
                    parts::part_bytes(file.size),
                    BTreeSet::new(),
                    false,
                ),
            );
        }
        self.registered = true;
        self.last_activity = Instant::now();
        self.next_progress = Instant::now() + PROGRESS_EVERY;
        Ok(())
    }

    /// 推进哈希，并为已完整落盘的分片起上传。
    async fn advance(&mut self, layout: &[FileLayout], coverage: &[Coverage]) {
        for (file_layout, cover) in layout.iter().zip(coverage) {
            let idx = file_layout.idx;
            let (needs_hash, ready, part_bytes) = match self.files.get(&idx) {
                // 服务端已落定的文件：不哈希、不上传。
                Some(state) if state.done => continue,
                Some(state) => (
                    state.digest.is_none(),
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
            if !needs_hash && ready.is_empty() {
                continue;
            }
            let size = file_layout.size;
            let path = match self.located.get(&idx) {
                Some(path) => Some(path.clone()),
                None if size == 0 => None,
                None => {
                    let found = self.source.locate(idx).await;
                    if let Some(path) = &found {
                        self.located.insert(idx, path.clone());
                    }
                    found
                }
            };
            if needs_hash {
                self.advance_hash(idx, size, cover, path.as_deref()).await;
            }
            // 空文件没有分片（`ready` 恒空）：不签名、不上传，由服务端在收尾时直接落定。
            for number in ready {
                if self.inflight_total >= MAX_INFLIGHT_PARTS {
                    return;
                }
                let (start, end) = parts::part_range(number, size, part_bytes);
                let Some(job_path) = path.clone() else {
                    break;
                };
                self.spawn_upload(idx, number, job_path, start, end);
            }
        }
    }

    async fn advance_hash(&mut self, idx: u32, size: u64, cover: &Coverage, path: Option<&Path>) {
        let Some(state) = self.files.get_mut(&idx) else {
            return;
        };
        if size == 0 {
            state.digest = Some(PrefixHasher::new().finish_hex());
            return;
        }
        let target = cover
            .prefix()
            .min(size)
            .min(state.hasher.hashed().saturating_add(HASH_STEP));
        if target <= state.hasher.hashed() {
            return;
        }
        let Some(path) = path else {
            return;
        };
        match state.hasher.advance(path, target).await {
            Ok(()) => {
                self.last_activity = Instant::now();
                if state.hasher.hashed() >= size {
                    let hasher = std::mem::replace(&mut state.hasher, PrefixHasher::new());
                    state.digest = Some(hasher.finish_hex());
                }
            }
            Err(error) => {
                tracing::debug!(task = %self.task_id, idx, %error, "hash read failed, will relocate");
                self.located.remove(&idx);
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

    /// 每个文件都已落定（服务端已有，或已哈希完且所有分片都已上传）。
    fn finished(&self) -> bool {
        !self.files.is_empty() && self.files.values().all(FileState::settled)
    }

    async fn maybe_report(&mut self, snapshot: &Snapshot, force: bool) -> Result<(), Stop> {
        let now = Instant::now();
        let early = self.pending_parts.len() >= MAX_PENDING_PARTS
            && now.duration_since(self.last_report) >= EARLY_REPORT_GAP;
        if !(force || early || now >= self.next_progress) {
            return Ok(());
        }
        self.last_report = now;
        let parts = (!self.pending_parts.is_empty()).then_some(self.pending_parts.as_slice());
        let request = ProgressRequest {
            task_id: &self.task_id,
            lease_epoch: self.epoch,
            bytes_done: snapshot.bytes_done,
            bytes_total: snapshot.bytes_total,
            files: None,
            parts,
            private: None,
        };
        match self
            .env
            .client
            .post::<_, ProgressResponse>("progress", &request)
            .await
        {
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
            Err(error) if force => Err(Stop::fail(
                "node_api",
                format!("进度回报失败: {error}"),
                true,
            )),
            Err(error) => {
                // 暂时回报不了不影响取源与上传；待回报的分片保留到下一次。
                tracing::warn!(task = %self.task_id, %error, "progress report failed");
                self.next_progress = now + PROGRESS_RETRY;
                Ok(())
            }
        }
    }

    /// 收尾：把本次租约里取到的文件 sha256 交给服务端；服务端接受（202）后在后台落定，worker 随即视为完成。
    /// 服务端已落定的文件不再带上。
    async fn complete(&mut self) -> Result<(), Stop> {
        let digests: Vec<FileDigest> = self
            .files
            .iter()
            .filter(|(_, file)| !file.done)
            .filter_map(|(idx, file)| {
                file.digest.as_ref().map(|digest| FileDigest {
                    idx: *idx,
                    sha256: digest.clone(),
                    size: file.size,
                })
            })
            .collect();
        send_complete(&self.env.client, &self.task_id, self.epoch, &digests).await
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

/// 发 `complete`（可重试；重发幂等，服务端已接受时再次回 202）。
async fn send_complete(
    client: &NodeClient,
    task_id: &str,
    lease_epoch: i64,
    digests: &[FileDigest],
) -> Result<(), Stop> {
    let request = CompleteRequest {
        task_id,
        lease_epoch,
        files: digests,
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

/// 收尾 `complete` 请求体的字节数上界：每个文件按最长（64 位十六进制 sha256）的一条计。
fn complete_body_estimate(task_id: &str, lease_epoch: i64, layout: &[FileLayout]) -> usize {
    let base = json_len(&CompleteRequest {
        task_id,
        lease_epoch,
        files: &[],
    });
    let mut total = base;
    for file in layout {
        let entry = FileDigest {
            idx: file.idx,
            sha256: "0".repeat(64),
            size: file.size,
        };
        // +1：数组里的逗号分隔符。
        total = total.saturating_add(json_len(&entry)).saturating_add(1);
    }
    total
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
        // 与分类无关：仍按可重试的取源失败处理。
        assert_eq!(classify_engine_error(raw, false), ("fetch_failed", true));
        let other = "probes failed: plain GET=404";
        assert_eq!(humanize_egress_error(other), other);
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
    fn complete_estimate_bounds_the_real_body() {
        let layout: Vec<FileLayout> = (0..50u32)
            .map(|idx| FileLayout {
                idx,
                path: format!("dir/file-{idx}.bin"),
                size: u64::from(idx) * 1_000_003,
            })
            .collect();
        let digests: Vec<FileDigest> = layout
            .iter()
            .map(|file| FileDigest {
                idx: file.idx,
                sha256: "f".repeat(64),
                size: file.size,
            })
            .collect();
        let real = serde_json::to_vec(&CompleteRequest {
            task_id: "task-1",
            lease_epoch: 3,
            files: &digests,
        })
        .unwrap();
        // 估算 = 真实长度 + 每个文件一个分隔逗号（最后一个文件没有，故恰好多 1）。
        assert_eq!(complete_body_estimate("task-1", 3, &layout), real.len() + 1);
    }

    #[test]
    fn oversized_complete_payload_is_detected_before_registering() {
        // 每个文件的 `complete` 条目约 100 字节：5 万个文件必然超过 4 MiB，而登记清单（无路径时）远小于它。
        let layout: Vec<FileLayout> = (0..50_000u32)
            .map(|idx| FileLayout {
                idx,
                path: String::new(),
                size: 1,
            })
            .collect();
        let estimate = complete_body_estimate("t", 1, &layout);
        assert!(estimate > MAX_REGISTER_BODY_BYTES, "estimate = {estimate}");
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
    fn settled_files_cover_done_and_fully_uploaded_ones() {
        let mut file = FileState::new(
            40 * 1024 * 1024,
            parts::MIN_PART_BYTES,
            BTreeSet::new(),
            false,
        );
        assert!(!file.settled());
        file.digest = Some("d".to_owned());
        assert!(!file.settled(), "分片还没传完");
        file.uploaded.extend([1, 2, 3]);
        assert!(file.settled());
        let done = FileState::new(
            40 * 1024 * 1024,
            parts::MIN_PART_BYTES,
            BTreeSet::new(),
            true,
        );
        assert!(done.settled());
        // 空文件没有分片：只要有摘要就算落定。
        let mut empty = FileState::new(0, parts::MIN_PART_BYTES, BTreeSet::new(), false);
        empty.digest = Some("e".to_owned());
        assert!(empty.settled());
    }
}
