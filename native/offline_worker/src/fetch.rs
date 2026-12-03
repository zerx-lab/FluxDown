//! 取源任务（`mode = "fetch"`）：建引擎任务 -> 登记文件 -> 边下边传 -> 汇总 sha256 -> `complete` / `fail`。
//!
//! 取源与上传解耦：每 500ms 读一次引擎状态快照（[`crate::source`]），凡是字节已全部落盘的 16 MiB 分片
//! 就立即起一个上传（HTTP 顺序、BT 乱序都一样），ETag 经 `progress.parts` 成批回报。
//!
//! 本地磁盘窗口的实际策略：
//! - 每个租约任务一个独占目录，`complete` / `fail` / 取消 / 租约丢失后整目录连同引擎任务一起删除；
//! - 引擎对 HTTP 预分配终态大小的临时文件、对 BT 预分配整盘文件并在完成时校验与搬移，已上传部分不能
//!   在引擎之下被抽走，所以不做「边传边删」；单任务占用 = 文件大小；
//! - 登记文件时按声明大小检查剩余空间（不足即以可重试的 `disk_full` 失败，换节点），运行中剩余空间低于
//!   下限同样失败；lease 前由 worker 保证空闲盘大于保留量。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxdown_engine::bt_task_files::layout_from_torrent_bytes;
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
use crate::uploader::{PartJob, UploadError, Uploader};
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

fn api_stop(context: &str, error: ApiError) -> Stop {
    match error {
        ApiError::LeaseLost | ApiError::Unauthorized => Stop::Gone,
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
            if layout_from_torrent_bytes(&bytes).is_none() {
                return Err("种子无法解析".to_owned());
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
            // 来源被连接期校验拦下的任务，换节点重试没有意义。
            let blocked = env.socks.denied_count() > denied_before;
            let (code, retryable_by_class) = classify_engine_error(&message, blocked);
            Err(Stop::fail(code, message, retryable && retryable_by_class))
        }
        other => other,
    }
}

struct FileState {
    size: u64,
    /// 之前的租约已经传好的分片（服务端有）。
    skip: BTreeSet<u32>,
    uploaded: BTreeSet<u32>,
    inflight: BTreeSet<u32>,
    hasher: PrefixHasher,
    digest: Option<String>,
}

impl FileState {
    fn new(size: u64, skip: BTreeSet<u32>) -> Self {
        Self {
            size,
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

    fn all_parts_done(&self) -> bool {
        self.inflight.is_empty()
            && (1..=parts::part_count(self.size)).all(|number| self.is_done(number))
    }
}

struct UploadDone {
    idx: u32,
    number: u32,
    size: u64,
    result: Result<String, UploadError>,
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
                    FileState::new(file.size, file.done_parts.iter().copied().collect()),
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
                Ok(etag) => {
                    file.uploaded.insert(done.number);
                    self.pending_parts.push(PartEntry {
                        idx: done.idx,
                        number: done.number,
                        etag,
                        size: done.size,
                    });
                    self.last_activity = Instant::now();
                }
                Err(UploadError::Gone) => return Err(Stop::Gone),
                Err(UploadError::Canceled) => return Err(Stop::Canceled),
                Err(UploadError::Read(message)) => {
                    tracing::debug!(task = %self.task_id, %message, "part not readable yet, will retry");
                    self.located.remove(&done.idx);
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
            parts: None,
        };
        // 节点 API 请求体上限 64 KiB，文件清单只能一次性登记：超限的种子无法在离线下载里处理。
        let encoded = serde_json::to_vec(&request).map_or(usize::MAX, |body| body.len());
        if encoded > MAX_REGISTER_BODY_BYTES {
            return Err(Stop::fail(
                "too_many_files",
                format!(
                    "文件清单过大（{} 个文件），超出节点 API 请求体上限",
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
            self.files
                .insert(file.idx, FileState::new(file.size, BTreeSet::new()));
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
            let (needs_hash, ready) = match self.files.get(&idx) {
                Some(state) => (
                    state.digest.is_none(),
                    parts::ready_parts(
                        cover,
                        state.size,
                        |number| state.is_done(number),
                        |number| state.inflight.contains(&number),
                    ),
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
            for number in ready {
                if self.inflight_total >= MAX_INFLIGHT_PARTS {
                    return;
                }
                let (start, end) = parts::part_range(number, size);
                let Some(job_path) = path.clone().or_else(|| (size == 0).then(PathBuf::new)) else {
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

    /// 每个文件都已哈希完、所有分片都已上传。
    fn finished(&self) -> bool {
        !self.files.is_empty()
            && self
                .files
                .values()
                .all(|file| file.digest.is_some() && file.all_parts_done())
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

    async fn complete(&mut self) -> Result<(), Stop> {
        let digests: Vec<FileDigest> = self
            .files
            .iter()
            .filter_map(|(idx, file)| {
                file.digest.as_ref().map(|digest| FileDigest {
                    idx: *idx,
                    sha256: digest.clone(),
                    size: file.size,
                })
            })
            .collect();
        let request = CompleteRequest {
            task_id: &self.task_id,
            lease_epoch: self.epoch,
            files: &digests,
        };
        self.env
            .client
            .post_retry::<_, Empty>("complete", &request, 5)
            .await
            .map_err(|error| api_stop("complete 被拒绝", error))?;
        Ok(())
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
