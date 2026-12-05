//! HTTP 来源的有界窗口中转：边下边传边删，本地盘只放「已下载、还没传完」的窗口。
//!
//! 引擎不参与 HTTP（BT 仍走引擎整文件落盘，见 [`crate::fetch`]）。每个来源请求都经
//! [`crate::source_request::RequestContext`] 发出：带上租约里的 Cookie / User-Agent / Referer / 自定义头 /
//! HTTP Basic 与表单 POST 的方法、请求体，并由它逐跳跟随重定向（凭据按每一跳的作用域重新判定）。流程：
//!
//! 1. **探测**：`GET` + `Range: bytes=0-`（[`crate::http_source::classify_probe`]）。206 且 `Content-Range` 合法 =
//!    支持 Range、总长已知；200 + `Content-Length` = 顺序模式；200 无长度 = 长度未知模式。文件名由引擎的
//!    `naming` 纯函数从 `Content-Disposition` / 最终 URL / `Content-Type` 推导。表单 POST 的探测不带 `Range`
//!    （原方法与请求体只提交一次），只会走顺序 / 长度未知模式；POST 来源回 206 是自相矛盾，按
//!    `source_range_invalid` 处理。
//! 2. **登记**：大小已知就立即向服务端登记文件清单；续租时核对大小，不一致即 `source_changed`。
//! 3. **按模式取片并上传**：
//!    - Range：探测响应不丢，作为**首连接通道**从低端顺序读分片；并发工作者（每任务并发上限
//!      [`MAX_CONCURRENT_FETCHES`]，遇 429 / 503 退避并减半，连续成功后逐步恢复）从高端认领、各发 Range 请求，
//!      两头在中间相遇。每个分片 **先向账本预留、再发请求**，账本满了就等——这就是对来源的背压。并发请求都带
//!      `If-Range`，必须 206 且 `Content-Range` 精确匹配；租约 `done_parts` 里的分片完全不取。一次性鉴权 / 限连接
//!      的来源会拒绝并发请求（401 / 403 / 404 / 410，或不再遵守 Range）：此时不再开新连接，首连接通道读完剩下的
//!      所有分片；通道结束后剩下的分片回到普通 Range 请求（来源拒绝过并发则并发降到 1）。认领与通道细节见 [`lane`]。
//!    - 顺序（大小已知、无 Range，或表单 POST）：单连接顺序读，下一片拿到账本预留之前不再读 socket（TCP 背压）。
//!    - 长度未知：流式写一个本地缓冲文件、边写边向账本追加预留，读完才知道大小，随后登记并按片上传。
//!      这是已拍板的取舍：无长度来源罕见且通常小，不为它改服务端登记协议。
//! 4. 每个分片一个暂存文件（`<任务目录>/relay/0/<n>`），接收时边写边算 sha256（接收哈希）；上传器边读边传、
//!    边算，与接收哈希对不上就作废重取（Range 模式；累计 [`MAX_CORRUPTIONS`] 次即 `local_corruption`）。
//!    分片传完即删文件、还预留。
//! 5. **分轨**（视频 + 音频，租约 `source.audioUrl`）：两个文件（序号 0 视频、序号 1 音频），首次租约先探测两条来源、
//!    一次登记两个文件，再依次取视频、音频（各自一套分片与暂存目录），`bytesDone` / `bytesTotal` 跨两轨累计；
//!    续租时已登记的文件直接按各自的 `doneParts` 续取，不必先登记。音频没有自己的请求上下文：与视频共用同一份
//!    Cookie / UA / Referer / 自定义头（表单 POST 的方法与请求体只属于视频地址）。
//!
//! 所有分片任务都挂在 [`run`] 持有的一个 `JoinSet` 上：任务以任何方式结束（成功、失败、取消、租约丢失）都先
//! `shutdown` 它并等待收拾完毕，暂存文件与预留由 [`Slot`] 的 `Drop` 归还，之后调用方才清理任务目录。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use fluxdown_engine::naming::extract_filename;
use reqwest::Response;
use reqwest::header::{HeaderMap, HeaderValue, IF_RANGE, RANGE};
use tokio::sync::Notify;
use tokio::task::{JoinError, JoinSet};
use tokio_util::bytes::Bytes;
use tokio_util::sync::CancellationToken;

use crate::content_match::Directives;
use crate::fetch::{
    DISK_CHECK_EVERY_TICKS, DISK_FLOOR, LEDGER_WAIT_MAX, Reporter, STALL_TIMEOUT, Stop, TICK,
    TaskEnv, api_stop, ledger_wait_stop, reserve_stop, send_complete,
};
use crate::fileio::{Slot, StagedWriter};
use crate::http_source::{
    NetClass, PartVerdict, ProbeError, READ_TIMEOUT, SEGMENTED_UNSUPPORTED, Shape, Verdict,
    backoff, check_part_response, classify_probe, classify_transport, evidence_of,
    is_permanent_status, is_policy_blocked, is_segmented_response, is_throttle, is_transient,
    retry_after, transport_text, validator_of, validator_text,
};
use crate::ledger::{Reservation, ReserveError};
use crate::parts;
use crate::source::check_relative_path;
use crate::source_request::{RequestContext, SendFailure};
use crate::sysinfo::disk_free_checked;
use crate::uploader::{PartJob, PartUploaded, UploadError};
use crate::wire::{
    CompleteFile, DirectiveAction, Evidence, FileEntry, LeasedFile, LeasedTask, PartEntry,
    ProgressRequest, ProgressResponse, SourceRequest,
};

mod gate;
mod lane;

use self::gate::{Cleared, clear};
use self::lane::{Claims, Lane, LaneStep, is_refusal_status, upload_lane_part};

/// 每任务同时取片的连接数上限。
pub const MAX_CONCURRENT_FETCHES: usize = 8;
/// 每任务「在窗口里」的分片数上限（持有账本预留：正在取、等上传、正在上传）。
pub const WINDOW_PARTS: usize = 16;
const MAX_FETCH_ATTEMPTS: u32 = 6;
const MAX_PROBE_ATTEMPTS: u32 = 3;
/// 同一任务里本地暂存数据与接收哈希不符的累计次数上限（达到即 `local_corruption`）。
pub const MAX_CORRUPTIONS: u32 = 2;
/// 服务端单文件上限（1 TiB）。
pub const MAX_FILE_BYTES: u64 = 1 << 40;
/// 长度未知来源向账本追加预留的步长。
const UNKNOWN_GROW_STEP: u64 = 16 * 1024 * 1024;
/// 连续成功这么多个分片后，并发上限恢复 1。
const RECOVER_AFTER_SUCCESSES: u32 = 4;
/// `Retry-After` 的采信上限。
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

type Tasks = JoinSet<Result<(), Stop>>;

// ---------------------------------------------------------------------------
// 并发上限（遇限流减半、成功后恢复）
// ---------------------------------------------------------------------------

struct ThrottleState {
    limit: usize,
    active: usize,
    streak: u32,
    /// 来源只允许一条连接：并发钉在 1，不再随连续成功恢复。
    pinned: bool,
}

/// 每任务的取片并发控制：上限随 429 / 503 减半（至少 1），连续成功后每次加 1，不超过初始上限。
pub struct Throttle {
    max: usize,
    state: Mutex<ThrottleState>,
    notify: Notify,
}

/// 一个取片并发名额；drop 即归还。
pub struct FetchPermit {
    throttle: Arc<Throttle>,
}

impl Throttle {
    #[must_use]
    pub fn new(max: usize) -> Arc<Self> {
        let max = max.max(1);
        Arc::new(Self {
            max,
            state: Mutex::new(ThrottleState {
                limit: max,
                active: 0,
                streak: 0,
                pinned: false,
            }),
            notify: Notify::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, ThrottleState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 当前并发上限。
    #[must_use]
    pub fn limit(&self) -> usize {
        self.lock().limit
    }

    /// 等一个并发名额；`cancel` 触发时返回 `None`。
    pub async fn acquire(self: &Arc<Self>, cancel: &CancellationToken) -> Option<FetchPermit> {
        loop {
            // 先登记等待再查状态：`notify_waiters` 对已创建的 `Notified` 保证送达，不会漏掉两步之间的释放。
            let notified = self.notify.notified();
            {
                let mut state = self.lock();
                if state.active < state.limit {
                    state.active += 1;
                    return Some(FetchPermit {
                        throttle: Arc::clone(self),
                    });
                }
            }
            tokio::select! {
                () = notified => {}
                () = cancel.cancelled() => return None,
            }
        }
    }

    /// 来源限流（429 / 503）：并发上限减半，最少 1。
    pub fn throttled(&self) {
        let mut state = self.lock();
        state.limit = (state.limit / 2).max(1);
        state.streak = 0;
    }

    /// 来源只允许一条连接（一次性 / 限连接）：并发降到 1，之后也不再恢复。
    pub fn pin_to_one(&self) {
        let mut state = self.lock();
        state.limit = 1;
        state.streak = 0;
        state.pinned = true;
    }

    /// 一个分片取成功：连续成功够多就把上限加回 1。
    pub fn succeeded(&self) {
        let raised = {
            let mut state = self.lock();
            state.streak += 1;
            if state.streak >= RECOVER_AFTER_SUCCESSES && !state.pinned && state.limit < self.max {
                state.limit += 1;
                state.streak = 0;
                true
            } else {
                false
            }
        };
        if raised {
            self.notify.notify_waiters();
        }
    }
}

impl Drop for FetchPermit {
    fn drop(&mut self) {
        {
            let mut state = self.throttle.lock();
            state.active = state.active.saturating_sub(1);
        }
        self.throttle.notify.notify_waiters();
    }
}

// ---------------------------------------------------------------------------
// 共享状态
// ---------------------------------------------------------------------------

/// 总大小尚未知的哨兵。
const TOTAL_UNKNOWN: u64 = u64::MAX;

/// 主循环与取片 / 上传任务共享的进度状态。
struct Shared {
    /// 本次租约内从来源收到的字节（重取的那次尝试先扣再计，不重复）。
    fetched: AtomicU64,
    /// 租约里已落定分片的字节（不再取）。
    settled: AtomicU64,
    total: AtomicU64,
    /// 正在等账本预留的分片数：等待本身不算停滞，但没有真进展满 [`LEDGER_WAIT_MAX`] 就放弃（见 [`Watch`]）。
    waiting: AtomicUsize,
    /// 正在上传（含排队等全局 PUT 名额）的分片数：一个 PUT 的超时可以比停滞上限还长，这期间不算停滞。
    uploading: AtomicUsize,
    /// 每完成一个分片、或顺序模式读过一块租约里已落定的字节，加 1；主循环据此刷新活动时间。
    activity: AtomicU64,
    corruptions: AtomicU32,
    /// 已上传、待经 `progress` 回报的分片。
    parts: Mutex<Vec<PartEntry>>,
}

impl Shared {
    fn new() -> Self {
        Self {
            fetched: AtomicU64::new(0),
            settled: AtomicU64::new(0),
            total: AtomicU64::new(TOTAL_UNKNOWN),
            waiting: AtomicUsize::new(0),
            uploading: AtomicUsize::new(0),
            activity: AtomicU64::new(0),
            corruptions: AtomicU32::new(0),
            parts: Mutex::new(Vec::new()),
        }
    }

    fn total(&self) -> Option<u64> {
        let total = self.total.load(Ordering::SeqCst);
        (total != TOTAL_UNKNOWN).then_some(total)
    }

    /// 含租约里已落定分片的进度字节，不超过总大小。
    fn bytes_done(&self) -> u64 {
        let done = self
            .settled
            .load(Ordering::SeqCst)
            .saturating_add(self.fetched.load(Ordering::SeqCst));
        self.total().map_or(done, |total| done.min(total))
    }

    fn take_parts(&self) -> Vec<PartEntry> {
        std::mem::take(&mut *self.parts.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// 计数器的 RAII 句柄：创建时加 1，drop 时减 1（任务以任何方式结束都不会漏减）。
struct CounterGuard<'a>(&'a AtomicUsize);

impl<'a> CounterGuard<'a> {
    fn enter(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for CounterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Ctx {
    env: TaskEnv,
    task_id: String,
    epoch: i64,
    /// 文件序号：视频 = 0，分轨任务的音频 = 1；登记、分片上传与暂存目录都按它区分。
    idx: u32,
    url: String,
    /// 租约里的请求上下文（没有就是普通 GET）：每个来源请求都经它发出、逐跳跟随重定向。
    request: RequestContext,
    relay_dir: PathBuf,
    shared: Shared,
    throttle: Arc<Throttle>,
    /// 服务端文件指令的最新快照（任务内各轨与 [`Reporter`] 共享）。
    directives: Arc<Directives>,
    /// 这一轨被服务端喊停（指令 `skip`，或签分片遇 409 `file_done`）：只停这一个文件，别的轨照常。
    skip: CancellationToken,
}

impl Ctx {
    fn part_path(&self, number: u32) -> PathBuf {
        self.relay_dir.join(number.to_string())
    }

    /// 向账本预留；放不下就排队等（等待期间任务不算停滞，但有上限，见 [`Watch`]）。
    async fn reserve(&self, bytes: u64) -> Result<Reservation, Stop> {
        let _waiting = CounterGuard::enter(&self.shared.waiting);
        self.env
            .ledger
            .reserve(bytes, &self.env.cancel)
            .await
            .map_err(reserve_stop)
    }

    /// 经来源 client 发一个取源请求（带租约里的请求上下文，逐跳跟随重定向）；`extra` 是分片专属头
    /// （`Range` / `If-Range`），每一跳都带。响应头等待不超过 [`READ_TIMEOUT`]。
    async fn send(&self, extra: &HeaderMap) -> Result<Response, SendError> {
        match self.request.send(&self.env.source_http, extra).await {
            Ok(response) => Ok(response),
            Err(SendFailure::Transport(error)) => {
                let blocked = is_policy_blocked(&error);
                Err(SendError {
                    net: if blocked {
                        None
                    } else {
                        classify_transport(&error)
                    },
                    blocked,
                    text: transport_text(error),
                })
            }
            Err(SendFailure::Timeout) => Err(SendError {
                text: format!("来源 {} 秒内没有回应", READ_TIMEOUT.as_secs()),
                blocked: false,
                net: Some(NetClass::Timeout),
            }),
            Err(SendFailure::Redirect(text)) => Err(SendError {
                text,
                blocked: false,
                net: None,
            }),
        }
    }

    fn record_part(&self, number: u32, size: u64, uploaded: PartUploaded) {
        self.shared
            .parts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(PartEntry {
                idx: self.idx,
                number,
                etag: uploaded.etag,
                size,
                elapsed_ms: Some(uploaded.elapsed_ms),
                failures: (uploaded.failures > 0).then_some(uploaded.failures),
            });
        self.shared.activity.fetch_add(1, Ordering::SeqCst);
    }
}

/// 主循环的活动观察。
///
/// - 真进展：取到新字节、完成 / 跳过分片、有分片在上传（PUT 自带超时，不算停滞）；
/// - 只在等账本：不算停滞（别的任务在腾空间），但没有真进展满 [`LEDGER_WAIT_MAX`] 就以可重试的 `disk_busy`
///   放弃，免得租约被账本里一个慢任务无限期占住；
/// - 其余情况没有动静超过 [`STALL_TIMEOUT`] 就是 `stalled`。
struct Watch {
    last_activity: Instant,
    /// 「只在等账本、没有真进展」的起点；有真进展或没在等就清空。
    ledger_wait_since: Option<Instant>,
    seen_fetched: u64,
    seen_activity: u64,
}

impl Watch {
    fn new() -> Self {
        Self {
            last_activity: Instant::now(),
            ledger_wait_since: None,
            seen_fetched: 0,
            seen_activity: 0,
        }
    }

    /// 观察一次所有轨的共享状态（单轨任务就是一个）：任何一轨有真进展都算进展。
    fn observe<'a>(&mut self, shared: impl IntoIterator<Item = &'a Shared>) {
        let mut fetched = 0u64;
        let mut activity = 0u64;
        let mut uploading = false;
        let mut waiting = false;
        for shared in shared {
            fetched = fetched.saturating_add(shared.fetched.load(Ordering::SeqCst));
            activity = activity.wrapping_add(shared.activity.load(Ordering::SeqCst));
            uploading |= shared.uploading.load(Ordering::SeqCst) > 0;
            waiting |= shared.waiting.load(Ordering::SeqCst) > 0;
        }
        let now = Instant::now();
        if fetched != self.seen_fetched || activity != self.seen_activity || uploading {
            self.seen_fetched = fetched;
            self.seen_activity = activity;
            self.last_activity = now;
            self.ledger_wait_since = None;
        } else if waiting {
            self.last_activity = now;
            self.ledger_wait_since.get_or_insert(now);
        } else {
            self.ledger_wait_since = None;
        }
    }

    /// 该不该放弃：等账本满 `ledger_max` 没有真进展 -> `disk_busy`（可重试）；没有任何动静超过 `stall` -> `stalled`。
    fn verdict(&self, stall: Duration, ledger_max: Duration) -> Option<Stop> {
        if let Some(since) = self.ledger_wait_since {
            let waited = since.elapsed();
            if waited >= ledger_max {
                return Some(ledger_wait_stop(waited));
            }
        }
        (self.last_activity.elapsed() > stall)
            .then(|| Stop::fail("stalled", "长时间没有任何进展", false))
    }
}

// ---------------------------------------------------------------------------
// 主循环
// ---------------------------------------------------------------------------

/// 一个来源地址（轨）的取源上下文：`idx` 0 = 视频，1 = 分轨任务的音频。
fn new_ctx(
    env: &TaskEnv,
    leased: &LeasedTask,
    idx: u32,
    url: String,
    request: Option<&SourceRequest>,
    save_dir: &Path,
    directives: &Arc<Directives>,
) -> Result<Arc<Ctx>, Stop> {
    let request = RequestContext::from_lease(&url, request)
        .map_err(|reason| Stop::fail("source_invalid", reason, false))?;
    Ok(Arc::new(Ctx {
        env: env.clone(),
        task_id: leased.task_id.clone(),
        epoch: leased.lease_epoch,
        idx,
        url,
        request,
        relay_dir: save_dir.join("relay").join(idx.to_string()),
        shared: Shared::new(),
        throttle: Throttle::new(MAX_CONCURRENT_FETCHES),
        directives: Arc::clone(directives),
        skip: CancellationToken::new(),
    }))
}

/// 音频地址的请求上下文：同一份头（Cookie / UA / Referer / 自定义头），但永远是无体 GET——表单 POST 的方法与
/// 请求体只属于视频地址。
fn audio_request(request: Option<&SourceRequest>) -> Option<SourceRequest> {
    request.map(|request| SourceRequest {
        method: None,
        headers: request.headers.clone(),
        body: None,
    })
}

/// 把各轨已上传、待回报的分片并入 `reporter`。
fn collect_parts(ctxs: &[Arc<Ctx>], reporter: &mut Reporter) {
    for ctx in ctxs {
        reporter.pending_parts.extend(ctx.shared.take_parts());
    }
}

/// 跨轨累计的进度：已完成字节之和，以及（每一轨的总大小都已知时）总大小之和。
fn progress(ctxs: &[Arc<Ctx>]) -> (u64, Option<u64>) {
    let mut done = 0u64;
    let mut total = Some(0u64);
    for ctx in ctxs {
        done = done.saturating_add(ctx.shared.bytes_done());
        total = total
            .zip(ctx.shared.total())
            .map(|(sum, size)| sum.saturating_add(size));
    }
    (done, total)
}

/// 租约里这个序号的文件在服务端已经落定（`done`）：不取、不上传、也不进 `complete`。
fn lease_file_done(leased: &LeasedTask, idx: u32) -> bool {
    leased.files.iter().any(|file| file.idx == idx && file.done)
}

/// 运行一个 HTTP 取源任务直到收尾：探测 -> 登记 -> 取片 / 上传 -> `complete`。
///
/// 分轨任务（`audio_url` 非空）有两个文件：序号 0 = 视频（`url`）、序号 1 = 音频；首次租约先探测两条来源再
/// 一次登记两个文件，然后依次取视频、音频，收尾时一并 `complete`。
///
/// # Errors
/// 任务停止原因（见 [`Stop`]）。
pub async fn run(
    env: &TaskEnv,
    leased: &LeasedTask,
    url: String,
    audio_url: Option<String>,
    save_dir: &Path,
) -> Result<(), Stop> {
    let mut reporter = Reporter::new(
        Arc::clone(&env.client),
        &leased.task_id,
        leased.lease_epoch,
        env.hold_budget,
    );
    let directives = Arc::clone(reporter.directives());
    let mut ctxs = vec![new_ctx(
        env,
        leased,
        0,
        url,
        leased.source.request.as_ref(),
        save_dir,
        &directives,
    )?];
    if let Some(audio_url) = audio_url {
        let request = audio_request(leased.source.request.as_ref());
        ctxs.push(new_ctx(
            env,
            leased,
            1,
            audio_url,
            request.as_ref(),
            save_dir,
            &directives,
        )?);
    }
    let mut tasks: Tasks = JoinSet::new();
    let outcome = supervise(env, &ctxs, leased, save_dir, &mut reporter, &mut tasks).await;
    // 不管怎么结束，先让所有分片任务停下并等它们收拾完（暂存文件删除、预留归还），调用方才清理任务目录。
    tasks.shutdown().await;
    let sizes = match outcome {
        Ok(sizes) => sizes,
        Err(stop) => {
            // 失败退出前尽量把已经上传的分片登记一次（下一个节点续租时不必重传）；这不能改变原来的失败。
            // 租约丢失 / 被取消时没有可回报的对象，不做。
            if matches!(stop, Stop::Fail { .. }) {
                collect_parts(&ctxs, &mut reporter);
                let (done, total) = progress(&ctxs);
                reporter.flush_before_fail(done, total).await;
            }
            return Err(stop);
        }
    };
    collect_parts(&ctxs, &mut reporter);
    let (done, total) = progress(&ctxs);
    reporter.flush(done, total).await?;
    // 租约里已落定的、被服务端 `skip` 的（内容匹配命中 / 签分片遇 `file_done`）都不取、不上传、不进 `complete`；
    // 全部文件都是这样时 `complete` 带空清单。
    let files: Vec<CompleteFile> = ctxs
        .iter()
        .zip(sizes)
        .filter(|(ctx, _)| !lease_file_done(leased, ctx.idx))
        .filter_map(|(ctx, size)| {
            let skipped = ctx.skip.is_cancelled()
                || ctx.directives.action(ctx.idx).0 == DirectiveAction::Skip;
            size.filter(|_| !skipped)
                .map(|size| CompleteFile { idx: ctx.idx, size })
        })
        .collect();
    send_complete(&env.client, &leased.task_id, leased.lease_epoch, &files).await
}

/// 驱动 [`produce`] 并同时做进度回报、停滞与磁盘守卫；返回每个文件（按序号）的大小。
async fn supervise(
    env: &TaskEnv,
    ctxs: &[Arc<Ctx>],
    leased: &LeasedTask,
    save_dir: &Path,
    reporter: &mut Reporter,
    tasks: &mut Tasks,
) -> Result<Vec<Option<u64>>, Stop> {
    let work = produce(ctxs, &leased.files, tasks);
    tokio::pin!(work);
    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut watch = Watch::new();
    let mut ticks = 0u32;
    loop {
        tokio::select! {
            result = &mut work => return result,
            _ = ticker.tick() => {}
            () = env.cancel.cancelled() => return Err(Stop::Canceled),
        }
        ticks = ticks.wrapping_add(1);
        collect_parts(ctxs, reporter);
        watch.observe(ctxs.iter().map(|ctx| &ctx.shared));
        let (done, total) = progress(ctxs);
        reporter.maybe_report(done, total).await?;
        // 服务端的 `skip` 随 progress 应答到达：只停对应的那一轨。
        for idx in reporter.directives().skipped() {
            for ctx in ctxs.iter().filter(|ctx| ctx.idx == idx) {
                ctx.skip.cancel();
            }
        }
        if let Some(stop) = watch.verdict(STALL_TIMEOUT, LEDGER_WAIT_MAX) {
            return Err(stop);
        }
        if ticks.is_multiple_of(DISK_CHECK_EVERY_TICKS)
            && let Some(free) = disk_free_checked(save_dir).await
            && free < DISK_FLOOR
        {
            return Err(Stop::fail(
                "disk_full",
                format!("节点剩余空间仅 {free} 字节"),
                true,
            ));
        }
    }
}

fn settle(joined: Result<Result<(), Stop>, JoinError>) -> Result<(), Stop> {
    match joined {
        Ok(result) => result,
        Err(error) => Err(Stop::fail(
            "internal",
            format!("分片任务异常退出: {error}"),
            true,
        )),
    }
}

/// 来源状态码 -> 任务失败：4xx（除 408 / 429）来源本身不可用，不换节点重试；其余可重试。
fn status_stop(status: reqwest::StatusCode) -> Stop {
    if is_permanent_status(status) {
        Stop::fail(
            "source_unavailable",
            format!("来源返回 HTTP {status}"),
            false,
        )
    } else {
        Stop::fail("fetch_failed", format!("来源返回 HTTP {status}"), true)
    }
}

fn io_stop(context: &str, error: &std::io::Error) -> Stop {
    if error.kind() == std::io::ErrorKind::StorageFull {
        Stop::fail("disk_full", format!("{context}: {error}"), true)
    } else {
        Stop::fail("local_io", format!("{context}: {error}"), true)
    }
}

/// 发请求失败：给人看的文本、是不是被本机出口按 SSRF 策略拦下的（来源地址落在私网 / 回环等被禁网段），以及
/// 传输层失败的类别（没有拿到任何 HTTP 应答；被拦下的、重定向本身不可跟随的没有类别）。
struct SendError {
    text: String,
    blocked: bool,
    net: Option<NetClass>,
}

/// 被拦下的来源：换节点同样会被拦，不可重试，也不必再重试同一个请求。
fn blocked_stop(error: SendError) -> Stop {
    Stop::fail("source_blocked", error.text, false)
}

// ---------------------------------------------------------------------------
// 探测、登记、模式选择
// ---------------------------------------------------------------------------

struct Probed {
    shape: Shape,
    response: Response,
    /// `If-Range` 用的校验器头（强 ETag 优先，否则 `Last-Modified`）。
    validator: Option<HeaderValue>,
    /// 同一个校验器的文本形式（`etag:..` / `lm:..`）：登记时上报给服务端，续租时与登记值核对。
    validator_text: Option<String>,
    name: String,
    /// 内容匹配证据（支持取样的探测结果 + 来源声明的摘要）：登记时上报，没有就不带。
    evidence: Option<Evidence>,
}

/// 探测响应里已经在手的前缀（用作第 1 片，不白白丢弃）。
struct Initial {
    response: Response,
    covered: u64,
}

enum Plan {
    Empty,
    Ranged {
        size: u64,
        initial: Initial,
    },
    Sequential {
        size: u64,
        /// 流的长度是来源声明的（`Content-Length`），而非续租清单推出来的。
        declared: bool,
        response: Response,
    },
    Unknown {
        response: Response,
    },
}

fn derive_name(url: &str, response: &Response) -> Result<String, Stop> {
    let resolved = extract_filename(response.headers(), url, response.url().as_str());
    check_relative_path(&resolved.name)
        .map_err(|error| Stop::fail("source_invalid", error.to_string(), false))?;
    Ok(resolved.name)
}

/// 来源连不上（探测全部尝试都是传输层失败）时写给用户的说明。`detail` 是最后一次失败的原因（已去掉地址）。
fn unreachable_message(class: NetClass, detail: &str) -> String {
    format!(
        "云端节点无法连接下载源（{}），所在网络可能无法访问该网站：{detail}",
        class.describe()
    )
}

async fn probe(ctx: &Ctx) -> Result<Probed, Stop> {
    // 表单 POST 的探测不带 `Range`：原方法与请求体只提交一次，也不会有并发分片。
    let mut ranged = !ctx.request.is_post();
    let mut last = String::new();
    // 全部尝试都是传输层失败（没拿到任何 HTTP 应答、原因可辨识）时 `unreachable` 保持为真，`net` 是最后一次的类别。
    let mut unreachable = true;
    let mut net: Option<NetClass> = None;
    let mut attempt = 0u32;
    while attempt < MAX_PROBE_ATTEMPTS {
        attempt += 1;
        let mut extra = HeaderMap::new();
        if ranged {
            extra.insert(RANGE, HeaderValue::from_static("bytes=0-"));
        }
        let response = match ctx.send(&extra).await {
            Ok(response) => response,
            Err(error) if error.blocked => return Err(blocked_stop(error)),
            Err(error) => {
                tracing::warn!(task = %ctx.task_id, attempt, error = %error.text, "source probe failed");
                match error.net {
                    Some(class) => net = Some(class),
                    None => unreachable = false,
                }
                last = error.text;
                tokio::time::sleep(backoff(attempt)).await;
                continue;
            }
        };
        let status = response.status();
        match classify_probe(
            status,
            response.headers(),
            response.content_length(),
            ranged,
        ) {
            Ok(Verdict::Shape(shape)) => {
                // HLS / DASH 分段清单：下回来的是清单文本而不是媒体，云端不支持，换节点也一样。
                if is_segmented_response(response.headers(), response.url()) {
                    return Err(Stop::fail(
                        "source_unsupported",
                        SEGMENTED_UNSUPPORTED,
                        false,
                    ));
                }
                let name = derive_name(&ctx.url, &response)?;
                return Ok(Probed {
                    shape,
                    validator: validator_of(response.headers()),
                    validator_text: validator_text(response.headers()),
                    evidence: evidence_of(response.headers(), shape),
                    name,
                    response,
                });
            }
            // 来源对 `bytes=0-` 回了 416 却不是空文件：去掉 Range 再探一次（不占重试次数）。
            Ok(Verdict::PlainRetry) => {
                unreachable = false;
                ranged = false;
                attempt -= 1;
            }
            Err(ProbeError::Status(status)) if is_transient(status) => {
                unreachable = false;
                last = format!("来源返回 HTTP {status}");
                let wait = retry_after(response.headers())
                    .unwrap_or_else(|| backoff(attempt))
                    .min(MAX_RETRY_AFTER);
                tracing::warn!(task = %ctx.task_id, attempt, %status, "source probe got a transient status");
                tokio::time::sleep(wait).await;
            }
            Err(ProbeError::Status(status)) => return Err(status_stop(status)),
            Err(ProbeError::RangeInvalid(message)) => {
                return Err(Stop::fail("source_range_invalid", message, true));
            }
        }
    }
    match net {
        Some(class) if unreachable => {
            Err(Stop::unreachable(unreachable_message(class, &last), class))
        }
        _ => Err(Stop::fail("fetch_failed", last, true)),
    }
}

/// 租约清单：每个来源地址（轨）一个文件，序号恰为 `0..tracks`（视频、分轨任务的音频）；清单为空 = 首次租约，
/// 全部未登记。返回按序号排列的登记。
fn registered_files(files: &[LeasedFile], tracks: usize) -> Result<Vec<Option<&LeasedFile>>, Stop> {
    let mut slots: Vec<Option<&LeasedFile>> = vec![None; tracks];
    if files.is_empty() {
        return Ok(slots);
    }
    let mismatch = || {
        Stop::fail(
            "source_changed",
            "续传清单与 HTTP 来源的文件结构不一致",
            false,
        )
    };
    for file in files {
        match usize::try_from(file.idx)
            .ok()
            .and_then(|idx| slots.get_mut(idx))
        {
            Some(slot) if slot.is_none() => *slot = Some(file),
            _ => return Err(mismatch()),
        }
    }
    if slots.iter().any(Option::is_none) {
        return Err(mismatch());
    }
    Ok(slots)
}

fn file_entry(
    ctx: &Ctx,
    name: &str,
    size: u64,
    validator: Option<&str>,
    evidence: Option<Evidence>,
) -> FileEntry {
    FileEntry {
        idx: ctx.idx,
        path: name.to_owned(),
        size,
        validator: validator.map(str::to_owned),
        evidence,
    }
}

/// 向服务端登记文件清单（一次请求；分轨任务的两个文件一起登记）。
async fn register_files(ctx: &Ctx, entries: &[FileEntry]) -> Result<(), Stop> {
    let total = entries
        .iter()
        .fold(0u64, |sum, entry| sum.saturating_add(entry.size));
    let request = ProgressRequest {
        task_id: &ctx.task_id,
        lease_epoch: ctx.epoch,
        bytes_done: 0,
        bytes_total: Some(total),
        files: Some(entries),
        parts: None,
        private: None,
        torrent_info: None,
        samples: None,
    };
    let response: ProgressResponse = ctx
        .env
        .client
        .post_retry("progress", &request, 4)
        .await
        .map_err(|error| api_stop("登记文件清单失败", error))?;
    if response.canceled {
        return Err(Stop::Canceled);
    }
    // 登记应答可能已经带了文件指令（内容匹配命中的 `skip`、等 BT 校验的 `hold` 等）。
    ctx.directives.absorb(&response);
    Ok(())
}

async fn register(
    ctx: &Ctx,
    name: &str,
    size: u64,
    validator: Option<&str>,
    evidence: Option<Evidence>,
) -> Result<(), Stop> {
    register_files(ctx, &[file_entry(ctx, name, size, validator, evidence)]).await
}

/// 还没传完的分片号（升序）：租约里已落定的不取。
#[must_use]
pub fn pending_parts(size: u64, part_bytes: u64, done: &BTreeSet<u32>) -> Vec<u32> {
    (1..=parts::part_count(size, part_bytes))
        .filter(|number| !done.contains(number))
        .collect()
}

/// 租约里已落定分片的字节数之和（用作进度起点）。
#[must_use]
pub fn settled_bytes(size: u64, part_bytes: u64, done: &BTreeSet<u32>) -> u64 {
    done.iter()
        .filter(|number| **number >= 1 && **number <= parts::part_count(size, part_bytes))
        .map(|number| {
            let (start, end) = parts::part_range(*number, size, part_bytes);
            end - start
        })
        .sum()
}

fn done_set(file: Option<&LeasedFile>) -> BTreeSet<u32> {
    file.map(|file| file.done_parts.iter().copied().collect())
        .unwrap_or_default()
}

/// 续租时来源内容必须还是登记时那份：服务端存了首次登记时的校验器（强 ETag / `Last-Modified`）就要对得上，
/// 否则「大小没变、内容变了」会让新旧字节拼进同一个对象。登记时没有校验器（来源没给、或服务端没存）不核对。
fn check_validator(registered: Option<&LeasedFile>, current: Option<&str>) -> Result<(), Stop> {
    let Some(expected) = registered.and_then(|file| file.validator.as_deref()) else {
        return Ok(());
    };
    if current == Some(expected) {
        return Ok(());
    }
    Err(Stop::fail(
        "source_changed",
        format!(
            "来源内容校验器与已登记的不一致（登记 {expected}，现在 {}）",
            current.unwrap_or("无")
        ),
        false,
    ))
}

/// 取全部文件：单轨任务一个，分轨任务两个（视频、音频，依次取）。返回每个文件（按序号）的大小。
async fn produce(
    ctxs: &[Arc<Ctx>],
    leased_files: &[LeasedFile],
    tasks: &mut Tasks,
) -> Result<Vec<Option<u64>>, Stop> {
    let registered = registered_files(leased_files, ctxs.len())?;
    if let ([ctx], [file]) = (ctxs, registered.as_slice()) {
        let fresh = file.is_none();
        return Ok(vec![fetch_or_skip(ctx, *file, None, fresh, tasks).await?]);
    }

    // 分轨：已登记（续租）就按登记续取；首次租约先探测两条来源、一次登记两个文件，之后两轨都按「已登记」处理。
    let mut first = None;
    let mut fresh = false;
    let announced: Vec<LeasedFile>;
    let files: Vec<&LeasedFile> = if registered.iter().all(Option::is_some) {
        registered.into_iter().flatten().collect()
    } else {
        let (probed, entries) = announce_tracks(ctxs).await?;
        first = Some(probed);
        fresh = true;
        announced = entries;
        announced.iter().collect()
    };
    // 进度的总量与起点：登记之后两个文件的大小都已知，不等轮到音频才算。
    for (ctx, &file) in ctxs.iter().zip(&files) {
        let part_bytes = part_bytes_for(ctx.env.min_part_bytes, Some(file), file.size);
        ctx.shared.total.store(file.size, Ordering::SeqCst);
        ctx.shared.settled.store(
            settled_bytes(file.size, part_bytes, &done_set(Some(file))),
            Ordering::SeqCst,
        );
    }
    let mut sizes = Vec::with_capacity(ctxs.len());
    for (position, (ctx, file)) in ctxs.iter().zip(files).enumerate() {
        // 只有第一轨的探测响应还在手；音频轨轮到时再探测一次（探测响应放在手里等整条视频取完会断掉）。
        let probed = if position == 0 { first.take() } else { None };
        sizes.push(fetch_or_skip(ctx, Some(file), probed, fresh, tasks).await?);
    }
    Ok(sizes)
}

/// 取一个文件（轨）；这一轨被服务端喊停（指令 `skip`，或签分片遇 409 `file_done`）就返回 `None`：
/// 停掉它的分片任务（暂存文件删除、预留归还）、清零它的进度，别的轨不受影响，也不进 `complete`。
async fn fetch_or_skip(
    ctx: &Arc<Ctx>,
    registered: Option<&LeasedFile>,
    probed: Option<Probed>,
    fresh: bool,
    tasks: &mut Tasks,
) -> Result<Option<u64>, Stop> {
    let result = tokio::select! {
        result = fetch_track(ctx, registered, probed, fresh, tasks) => Some(result),
        () = ctx.skip.cancelled() => None,
    };
    match result {
        // 取片失败的同时被喊停（上传遇 `file_done` 会让分片工作者带着错误退出）：喊停优先。
        Some(result) if !ctx.skip.is_cancelled() => result.map(Some),
        _ => {
            tasks.shutdown().await;
            ctx.shared.total.store(0, Ordering::SeqCst);
            ctx.shared.settled.store(0, Ordering::SeqCst);
            Ok(None)
        }
    }
}

/// 音频文件的登记名：视频、音频推导出同一个名字时音频改成 `<主名>.audio.<扩展名>`（没有扩展名就是 `<名>.audio`）。
#[must_use]
pub fn audio_file_name(video: &str, audio: &str) -> String {
    if !video.eq_ignore_ascii_case(audio) {
        return audio.to_owned();
    }
    match audio.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem}.audio.{extension}"),
        _ => format!("{audio}.audio"),
    }
}

/// 分轨任务首次租约：探测全部来源、一次登记全部文件。返回第一条来源的探测（它的响应留给取片用）与登记内容
/// （按服务端续租时会下发的形状，视作「刚登记过」）。
///
/// 每个文件登记前都要知道大小，所以没有声明长度的来源（流式、无 `Content-Length`）不支持分轨。
async fn announce_tracks(ctxs: &[Arc<Ctx>]) -> Result<(Probed, Vec<LeasedFile>), Stop> {
    let mut probed = Vec::with_capacity(ctxs.len());
    for ctx in ctxs {
        probed.push(probe(ctx).await?);
    }
    let mut sizes = Vec::with_capacity(probed.len());
    for found in &probed {
        sizes.push(match found.shape {
            Shape::Ranged { size, .. } | Shape::Sequential { size } => size,
            Shape::Empty => 0,
            Shape::Unknown => {
                return Err(Stop::fail(
                    "source_unsupported",
                    "分轨来源的视频与音频都必须声明文件大小（Content-Length），无法一次登记两个文件",
                    false,
                ));
            }
        });
    }
    // 账本放不下最大的一片就不必登记一份注定做不完的清单。
    for (ctx, &size) in ctxs.iter().zip(&sizes) {
        let largest = size.min(parts::part_bytes(size, ctx.env.min_part_bytes));
        let capacity = ctx.env.ledger.capacity();
        if largest > capacity {
            return Err(reserve_stop(ReserveError::ExceedsCapacity {
                requested: largest,
                capacity,
            }));
        }
    }
    let mut names: Vec<String> = probed.iter().map(|found| found.name.clone()).collect();
    if let [video, audio] = names.as_mut_slice() {
        *audio = audio_file_name(video, audio);
    }
    let entries: Vec<FileEntry> = ctxs
        .iter()
        .zip(&probed)
        .zip(sizes.iter().zip(&names))
        .map(|((ctx, found), (&size, name))| {
            file_entry(
                ctx,
                name,
                size,
                found.validator_text.as_deref(),
                found.evidence.clone(),
            )
        })
        .collect();
    let (Some(owner), Some(video)) = (ctxs.first(), probed.into_iter().next()) else {
        return Err(Stop::fail("internal", "分轨任务没有来源", false));
    };
    register_files(owner, &entries).await?;
    let announced = entries
        .into_iter()
        .map(|entry| LeasedFile {
            idx: entry.idx,
            path: entry.path,
            size: entry.size,
            upload_id: None,
            done_parts: Vec::new(),
            done: false,
            part_bytes: None,
            validator: entry.validator,
        })
        .collect();
    Ok((video, announced))
}

/// 取一个文件（轨）。`registered` 是服务端已有的登记（续租，或分轨任务刚统一登记过），没有就在探测后自己登记；
/// `probed` 是已经做过的探测（没有就现在探测）。
async fn fetch_track(
    ctx: &Arc<Ctx>,
    registered: Option<&LeasedFile>,
    probed: Option<Probed>,
    // 这个文件是本节点刚刚登记的（单轨首次租约、分轨统一登记之后）：取正文前要先过 [`clear`] 的指令门。
    fresh: bool,
    tasks: &mut Tasks,
) -> Result<u64, Stop> {
    let floor = ctx.env.min_part_bytes;
    // 租约里所有分片服务端都已有：只差收尾，不必再碰来源。
    if let Some(file) = registered {
        let part_bytes = parts::effective_part_bytes(file.part_bytes, file.size, floor);
        let done = done_set(registered);
        // 租约里 `done` 的文件（内容匹配命中、别的节点传完）：不取、不上传；没有 `doneParts` 也一样。
        if file.done || pending_parts(file.size, part_bytes, &done).is_empty() {
            ctx.shared.total.store(file.size, Ordering::SeqCst);
            ctx.shared.settled.store(file.size, Ordering::SeqCst);
            return Ok(file.size);
        }
    }

    let Probed {
        shape,
        response,
        validator,
        validator_text: source_validator,
        evidence,
        name,
    } = match probed {
        Some(probed) => probed,
        None => probe(ctx).await?,
    };
    let known_size = match shape {
        Shape::Ranged { size, .. } | Shape::Sequential { size } => Some(size),
        Shape::Empty => Some(0),
        Shape::Unknown => None,
    };
    if let (Some(file), Some(size)) = (registered, known_size)
        && file.size != size
    {
        return Err(Stop::fail(
            "source_changed",
            format!("来源大小 {size} 字节与已登记的 {} 字节不一致", file.size),
            false,
        ));
    }
    check_validator(registered, source_validator.as_deref())?;
    let plan = match (shape, registered) {
        (Shape::Empty, _) => Plan::Empty,
        (Shape::Ranged { size, covered }, _) => Plan::Ranged {
            size,
            initial: Initial { response, covered },
        },
        (Shape::Sequential { size }, _) => Plan::Sequential {
            size,
            declared: true,
            response,
        },
        // 续租时来源没有声明长度：登记值就是长度，读流时核对。
        (Shape::Unknown, Some(file)) => Plan::Sequential {
            size: file.size,
            declared: false,
            response,
        },
        (Shape::Unknown, None) => Plan::Unknown { response },
    };

    let done = done_set(registered);
    match plan {
        Plan::Empty => {
            if registered.is_none() {
                register(ctx, &name, 0, source_validator.as_deref(), None).await?;
            }
            ctx.shared.total.store(0, Ordering::SeqCst);
            Ok(0)
        }
        Plan::Ranged { size, initial } => {
            let part_bytes = part_bytes_for(floor, registered, size);
            begin_known(
                ctx,
                registered,
                &name,
                size,
                part_bytes,
                source_validator.as_deref(),
                evidence,
            )
            .await?;
            let mut initial = Some(initial);
            if fresh {
                match clear(ctx, size, validator.as_ref(), true).await? {
                    Cleared::Skip => return Ok(skip_track(ctx)),
                    // 等过指令：探测响应放久了会被来源断掉，不再留作首连接通道。
                    Cleared::Waited => initial = None,
                    Cleared::Go => {}
                }
            }
            let pending = pending_parts(size, part_bytes, &done);
            // 探测响应只在第 1 片还要取、且它覆盖得了整片时才留作首连接通道；否则立刻放掉连接。
            let initial = initial.filter(|initial| {
                pending.first() == Some(&1) && initial.covered >= size.min(part_bytes)
            });
            let spec = Arc::new(RangeSpec {
                size,
                part_bytes,
                validator,
                claims: Claims::new(pending, initial.is_some()),
            });
            run_ranged(ctx, &spec, initial, tasks).await?;
            Ok(size)
        }
        Plan::Sequential {
            size,
            declared,
            response,
        } => {
            let part_bytes = part_bytes_for(floor, registered, size);
            begin_known(
                ctx,
                registered,
                &name,
                size,
                part_bytes,
                source_validator.as_deref(),
                evidence,
            )
            .await?;
            // 不支持 Range 的来源没法取样（回答 `ok = false`），但服务端仍可能直接 `skip`。
            if fresh && matches!(clear(ctx, size, None, false).await?, Cleared::Skip) {
                return Ok(skip_track(ctx));
            }
            let body = Body::new(response, declared);
            run_sequential(ctx, size, part_bytes, &done, body, tasks).await?;
            Ok(size)
        }
        Plan::Unknown { response } => {
            run_unknown(ctx, response, &name, source_validator.as_deref(), tasks).await
        }
    }
}

/// 这一轨被喊停：让 [`fetch_or_skip`] 收尾。返回值只是占位的大小（喊停的轨不进 `complete`）。
fn skip_track(ctx: &Ctx) -> u64 {
    ctx.skip.cancel();
    0
}

fn part_bytes_for(floor: u64, registered: Option<&LeasedFile>, size: u64) -> u64 {
    registered.map_or_else(
        || parts::part_bytes(size, floor),
        |file| parts::effective_part_bytes(file.part_bytes, size, floor),
    )
}

/// 大小已知的来源：账本放得下最大的一片才登记（续租则已登记）、设总大小与进度起点。
async fn begin_known(
    ctx: &Ctx,
    registered: Option<&LeasedFile>,
    name: &str,
    size: u64,
    part_bytes: u64,
    validator: Option<&str>,
    evidence: Option<Evidence>,
) -> Result<(), Stop> {
    let largest = size.min(part_bytes);
    let capacity = ctx.env.ledger.capacity();
    if largest > capacity {
        // 一片都放不下：不必登记一份注定做不完的清单。
        return Err(reserve_stop(ReserveError::ExceedsCapacity {
            requested: largest,
            capacity,
        }));
    }
    if registered.is_none() {
        register(ctx, name, size, validator, evidence).await?;
    }
    ctx.shared.total.store(size, Ordering::SeqCst);
    ctx.shared.settled.store(
        settled_bytes(size, part_bytes, &done_set(registered)),
        Ordering::SeqCst,
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Range 模式
// ---------------------------------------------------------------------------

struct RangeSpec {
    size: u64,
    part_bytes: u64,
    validator: Option<HeaderValue>,
    /// 分片认领表：并发工作者与首连接通道共用。
    claims: Claims,
}

/// 一个分片在文件里的位置。
#[derive(Clone, Copy)]
struct Span {
    number: u32,
    start: u64,
    len: u64,
}

/// 驱动 Range 模式：首连接通道（有就用）从低端顺序读分片，并发工作者从高端认领，两头在中间相遇。
///
/// 通道结束（相遇 / 字节读完 / 断流）后，队列里剩下的分片都交给并发工作者按普通 Range 请求取。
async fn run_ranged(
    ctx: &Arc<Ctx>,
    spec: &Arc<RangeSpec>,
    initial: Option<Initial>,
    tasks: &mut Tasks,
) -> Result<(), Stop> {
    let mut lane = initial.map(Lane::new);
    loop {
        spawn_workers(ctx, spec, tasks);
        let Some(active) = lane.as_mut() else {
            match tasks.join_next().await {
                Some(joined) => settle(joined)?,
                None if spec.claims.has_free() => {
                    return Err(Stop::fail(
                        "internal",
                        "分片队列没有取完，却没有工作者可以取",
                        true,
                    ));
                }
                None => return Ok(()),
            }
            continue;
        };
        while tasks.len() >= WINDOW_PARTS {
            if let Some(joined) = tasks.join_next().await {
                settle(joined)?;
            }
        }
        match with_workers(active.step(ctx, spec), ctx, spec, tasks).await? {
            LaneStep::Part(part) => {
                tasks.spawn(upload_lane_part(Arc::clone(ctx), Arc::clone(spec), part));
            }
            LaneStep::Ended => {
                lane = None;
                spec.claims.end_lane();
                // 来源拒绝过并发请求：剩下的分片也只能一条一条取。
                if spec.claims.is_refused() {
                    ctx.throttle.pin_to_one();
                }
            }
        }
    }
}

/// 给队列里还没人管的分片补并发工作者（每个分片至多一个，总数受窗口限制）。
fn spawn_workers(ctx: &Arc<Ctx>, spec: &Arc<RangeSpec>, tasks: &mut Tasks) {
    // 通道还活着时留一个名额给它自己的上传任务，工作者不能把窗口占满。
    let room = WINDOW_PARTS - usize::from(spec.claims.lane_alive());
    while tasks.len() < room && spec.claims.register_worker() {
        tasks.spawn(range_part(Arc::clone(ctx), Arc::clone(spec)));
    }
}

/// 在 `work` 进行的同时收割已结束的任务（出错立刻让整个任务失败），并为腾出的窗口补并发工作者。
async fn with_workers<T>(
    work: impl Future<Output = Result<T, Stop>>,
    ctx: &Arc<Ctx>,
    spec: &Arc<RangeSpec>,
    tasks: &mut Tasks,
) -> Result<T, Stop> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            result = &mut work => return result,
            Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                settle(joined)?;
                spawn_workers(ctx, spec, tasks);
            }
        }
    }
}

/// 一个并发工作者的完整生命周期：预留 -> 并发名额 -> 认领分片 -> 取 -> 传 -> 删 -> 还预留。
///
/// 分片号一直留在队列里，直到工作者拿到账本预留和并发名额、马上要发请求才认领：首连接通道随时能从低端接手，
/// 来源拒绝并发后还没认领的工作者也不会白白发请求。账本按一整片预留，尾片比整片短，认领后把多出的还回去。
async fn range_part(ctx: Arc<Ctx>, spec: Arc<RangeSpec>) -> Result<(), Stop> {
    let claims = &spec.claims;
    if !claims.workers_may_claim() {
        claims.worker_left();
        return Ok(());
    }
    let reservation = ctx.reserve(spec.size.min(spec.part_bytes)).await?;
    let Some(permit) = ctx.throttle.acquire(&ctx.env.cancel).await else {
        return Err(Stop::Canceled);
    };
    let Some(number) = claims.claim_for_worker() else {
        return Ok(());
    };
    let (start, end) = parts::part_range(number, spec.size, spec.part_bytes);
    let span = Span {
        number,
        start,
        len: end - start,
    };
    let mut slot = Slot::new(ctx.part_path(number), reservation);
    slot.shrink_to(span.len);
    let mut permit = Some(permit);
    loop {
        let hash = match fetch_part(&ctx, &spec, span, slot.path(), permit.take()).await? {
            Fetched::Hash(hash) => hash,
            Fetched::Refused(stop) => {
                // 先删暂存文件、再把分片退给通道（顺序见 `Claims::hand_back`）；通道已结束就按原因失败。
                if claims.hand_back(slot, number).await {
                    tracing::info!(task = %ctx.task_id, part = number, "part given back to the first-connection lane");
                    return Ok(());
                }
                return Err(stop);
            }
        };
        match upload_part(&ctx, number, slot.path(), 0, span.len, Some(hash)).await? {
            Uploaded::Done(uploaded) => {
                ctx.record_part(number, span.len, uploaded);
                slot.discard().await;
                return Ok(());
            }
            Uploaded::Corrupt(reason) => on_corrupt(&ctx, number, span.len, &reason)?,
        }
    }
}

/// 暂存数据与接收哈希对不上：这一片在进度里的贡献先扣掉（重取会重新计）、累计次数加一；达到
/// [`MAX_CORRUPTIONS`] 就让任务失败，否则由调用方重取。
fn on_corrupt(ctx: &Ctx, number: u32, len: u64, reason: &str) -> Result<(), Stop> {
    ctx.shared.fetched.fetch_sub(len, Ordering::SeqCst);
    let seen = ctx.shared.corruptions.fetch_add(1, Ordering::SeqCst) + 1;
    tracing::warn!(task = %ctx.task_id, part = number, seen, %reason, "staged part is corrupt, refetching");
    if seen >= MAX_CORRUPTIONS {
        return Err(Stop::fail(
            "local_corruption",
            format!("本地暂存数据 {seen} 次与接收时的哈希不一致（磁盘可能损坏）: {reason}"),
            true,
        ));
    }
    Ok(())
}

enum Attempt {
    Fatal(Stop),
    /// 来源不让并发取这个分片（401 / 403 / 404 / 410，或不再遵守 Range）。首连接通道还活着 = 来源不允许多连接，
    /// 分片退回队列；否则就是 `Stop`（与没有通道时的处理一致）。
    Refusal(Stop),
    Retry {
        message: String,
        wait: Option<Duration>,
        throttled: bool,
    },
}

impl Attempt {
    fn retry(message: String) -> Self {
        Self::Retry {
            message,
            wait: None,
            throttled: false,
        }
    }
}

/// 一个分片取到了暂存文件，或这个工作者不再取它。
enum Fetched {
    Hash([u8; 32]),
    /// 来源不让并发取这个分片（拒绝 / 应答与已登记的对不上 / 重试耗尽）。调用方须**先**丢掉暂存文件、**再**用
    /// [`Claims::hand_back`] 把分片退给还活着的首连接通道；通道已结束就以这个 `Stop` 失败。
    Refused(Stop),
}

/// 分片取源失败：已尝试 `attempts` 次，`last` 是最后一次的原因。
fn fetch_failed(number: u32, attempts: u32, last: &str) -> Stop {
    Stop::fail(
        "fetch_failed",
        format!("分片 {number} 取源失败 {attempts} 次: {last}"),
        true,
    )
}

/// 取一个已认领的分片到暂存文件（含重试、退避与限流降并发），返回接收哈希。`first_permit` 是认领时已经拿到的并发名额，
/// 用于第一次尝试。
///
/// 首连接通道还活着时，并发请求失败不让整个任务失败：被拒绝、应答对不上、重试耗尽、或重试前发现别的请求已经被拒绝
/// （来源不允许多连接），都返回 [`Fetched::Refused`]，分片交给通道。
async fn fetch_part(
    ctx: &Ctx,
    spec: &RangeSpec,
    span: Span,
    path: &Path,
    mut first_permit: Option<FetchPermit>,
) -> Result<Fetched, Stop> {
    // 来源已拒绝过并发请求（通道还活着）：别的请求都被拒了，这个分片不再重试，交给通道。
    let refused_meanwhile = |attempts: u32, last: &str| {
        spec.claims
            .closed_to_workers()
            .then(|| Fetched::Refused(fetch_failed(span.number, attempts, last)))
    };
    let mut last = String::new();
    for attempt in 1..=MAX_FETCH_ATTEMPTS {
        if attempt > 1
            && let Some(refused) = refused_meanwhile(attempt - 1, &last)
        {
            return Ok(refused);
        }
        let permit = match first_permit.take() {
            Some(permit) => permit,
            None => ctx
                .throttle
                .acquire(&ctx.env.cancel)
                .await
                .ok_or(Stop::Canceled)?,
        };
        let outcome = fetch_range_once(ctx, spec, span, path).await;
        drop(permit);
        match outcome {
            Ok(hash) => {
                ctx.throttle.succeeded();
                return Ok(Fetched::Hash(hash));
            }
            Err(Attempt::Fatal(stop)) => return Err(stop),
            Err(Attempt::Refusal(stop)) => return Ok(Fetched::Refused(stop)),
            Err(Attempt::Retry {
                message,
                wait,
                throttled,
            }) => {
                if throttled {
                    ctx.throttle.throttled();
                }
                tracing::warn!(task = %ctx.task_id, part = span.number, attempt, throttled, %message, "part fetch failed");
                last = message;
                if attempt < MAX_FETCH_ATTEMPTS {
                    // 退避可能长达一分钟（`Retry-After`）：睡之前先看，别让通道在这期间干等这个分片。
                    if let Some(refused) = refused_meanwhile(attempt, &last) {
                        return Ok(refused);
                    }
                    tokio::time::sleep(wait.unwrap_or_else(|| backoff(attempt))).await;
                }
            }
        }
    }
    Ok(Fetched::Refused(fetch_failed(
        span.number,
        MAX_FETCH_ATTEMPTS,
        &last,
    )))
}

async fn send_range(ctx: &Ctx, spec: &RangeSpec, span: Span) -> Result<Response, Attempt> {
    let last = span.start + span.len - 1;
    let range = HeaderValue::from_str(&format!("bytes={}-{last}", span.start))
        .map_err(|_| Attempt::Fatal(Stop::fail("internal", "Range 请求头构造失败", true)))?;
    let mut extra = HeaderMap::new();
    extra.insert(RANGE, range);
    if let Some(validator) = &spec.validator {
        extra.insert(IF_RANGE, validator.clone());
    }
    let response = ctx.send(&extra).await.map_err(|error| {
        if error.blocked {
            Attempt::Fatal(blocked_stop(error))
        } else {
            Attempt::retry(error.text)
        }
    })?;
    let status = response.status();
    match check_part_response(
        status,
        response.headers(),
        response.content_length(),
        span.start,
        span.len,
        spec.size,
        spec.validator.is_some(),
    ) {
        PartVerdict::Ok => {
            // 来源认可了这个并发请求：首连接通道遇到这个分片就知道有人在取。
            spec.claims.confirm(span.number);
            Ok(response)
        }
        // 内容已变 / 总长对不上（含一次性链接第二次请求常见的 200 + 「已失效」页面）：首连接通道还活着时，通道手里的
        // 响应自成一体，由它读完；通道已结束时与原来一样失败（`Fetched::Refused` 的 `Stop`，不可重试）。
        PartVerdict::Changed(message) => Err(Attempt::Refusal(Stop::fail(
            "source_changed",
            message,
            false,
        ))),
        PartVerdict::RangeInvalid(message) => Err(Attempt::Refusal(Stop::fail(
            "source_range_invalid",
            message,
            true,
        ))),
        PartVerdict::Status(status) if is_refusal_status(status) => {
            Err(Attempt::Refusal(status_stop(status)))
        }
        PartVerdict::Status(status) if is_permanent_status(status) => {
            Err(Attempt::Fatal(status_stop(status)))
        }
        PartVerdict::Status(status) => Err(Attempt::Retry {
            message: format!("来源返回 HTTP {status}"),
            wait: retry_after(response.headers()).map(|wait| wait.min(MAX_RETRY_AFTER)),
            throttled: is_throttle(status),
        }),
    }
}

async fn fetch_range_once(
    ctx: &Ctx,
    spec: &RangeSpec,
    span: Span,
    path: &Path,
) -> Result<[u8; 32], Attempt> {
    let mut response = send_range(ctx, spec, span).await?;
    let mut writer = StagedWriter::create(path, true)
        .await
        .map_err(|error| Attempt::Fatal(io_stop("创建暂存文件失败", &error)))?;
    let mut received = 0u64;
    let streamed = stream_range(ctx, &mut response, &mut writer, span, &mut received).await;
    let finished = match streamed {
        Ok(()) => writer
            .finish()
            .await
            .map_err(|error| Attempt::Fatal(io_stop("写入暂存文件失败", &error))),
        Err(error) => Err(error),
    };
    match finished {
        Ok((_, Some(hash))) => Ok(hash),
        Ok((_, None)) => Err(Attempt::Fatal(Stop::fail(
            "internal",
            "暂存写入器没有给出接收哈希",
            true,
        ))),
        Err(error) => {
            // 这次尝试收到的字节不算进度（重试会重新计）。
            ctx.shared.fetched.fetch_sub(received, Ordering::SeqCst);
            Err(error)
        }
    }
}

async fn stream_range(
    ctx: &Ctx,
    response: &mut Response,
    writer: &mut StagedWriter,
    span: Span,
    received: &mut u64,
) -> Result<(), Attempt> {
    while *received < span.len {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => {
                return Err(Attempt::retry(format!(
                    "来源连接提前结束，分片 {} 只收到 {received}/{} 字节",
                    span.number, span.len
                )));
            }
            Err(error) => return Err(Attempt::retry(transport_text(error))),
        };
        let room = usize::try_from(span.len - *received).unwrap_or(usize::MAX);
        if chunk.len() > room {
            return Err(Attempt::Fatal(Stop::fail(
                "source_range_invalid",
                format!("分片 {} 的响应体比请求的区间长", span.number),
                true,
            )));
        }
        writer
            .write(&chunk)
            .await
            .map_err(|error| Attempt::Fatal(io_stop("写入暂存文件失败", &error)))?;
        *received += chunk.len() as u64;
        ctx.shared
            .fetched
            .fetch_add(chunk.len() as u64, Ordering::SeqCst);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 上传
// ---------------------------------------------------------------------------

enum Uploaded {
    Done(PartUploaded),
    /// 本地暂存数据与接收时对不上（哈希不符，或文件读不出来）。
    Corrupt(String),
}

async fn upload_part(
    ctx: &Ctx,
    number: u32,
    path: &Path,
    start: u64,
    end: u64,
    expect_sha256: Option<[u8; 32]>,
) -> Result<Uploaded, Stop> {
    let _uploading = CounterGuard::enter(&ctx.shared.uploading);
    let job = PartJob {
        task_id: ctx.task_id.clone(),
        lease_epoch: ctx.epoch,
        idx: ctx.idx,
        number,
        path: path.to_path_buf(),
        start,
        end,
        expect_sha256,
    };
    match ctx.env.uploader.upload(&job).await {
        Ok(uploaded) => Ok(Uploaded::Done(uploaded)),
        Err(UploadError::Gone) => Err(Stop::Gone),
        Err(UploadError::Canceled) => Err(Stop::Canceled),
        Err(UploadError::Mismatch) => {
            Ok(Uploaded::Corrupt("上传流哈希与接收哈希不一致".to_owned()))
        }
        Err(UploadError::Read(message)) => Ok(Uploaded::Corrupt(message)),
        Err(UploadError::Rejected(message)) => Err(Stop::fail("upload_rejected", message, false)),
        Err(UploadError::FileDone) => {
            // 服务端说这个文件已经落定（内容匹配命中）：只停这一轨，别的轨照常。
            ctx.skip.cancel();
            Err(Stop::Canceled)
        }
        Err(UploadError::Failed(message)) => Err(Stop::fail("upload_failed", message, true)),
    }
}

/// 暂存好的分片上传、删除、还预留（顺序模式没法单片重取，数据损坏即失败）。
async fn upload_staged(
    ctx: Arc<Ctx>,
    number: u32,
    len: u64,
    slot: Slot,
    hash: [u8; 32],
) -> Result<(), Stop> {
    match upload_part(&ctx, number, slot.path(), 0, len, Some(hash)).await? {
        Uploaded::Done(uploaded) => {
            ctx.record_part(number, len, uploaded);
            slot.discard().await;
            Ok(())
        }
        Uploaded::Corrupt(reason) => Err(corrupt_stop(number, &reason)),
    }
}

fn corrupt_stop(number: u32, reason: &str) -> Stop {
    Stop::fail(
        "local_corruption",
        format!("分片 {number} 的本地暂存数据已损坏（{reason}），该来源无法单片重取"),
        true,
    )
}

/// 在 `work` 进行的同时收割上传任务：上传出错立刻让整个任务失败，而不是等到下一次轮询。
async fn with_uploads<T>(
    work: impl Future<Output = Result<T, Stop>>,
    uploads: &mut Tasks,
) -> Result<T, Stop> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            result = &mut work => return result,
            Some(joined) = uploads.join_next(), if !uploads.is_empty() => settle(joined)?,
        }
    }
}

// ---------------------------------------------------------------------------
// 顺序模式
// ---------------------------------------------------------------------------

/// 单连接的响应体，按任意字节数切块读取；块跨分片边界时多出的部分留到下一片。
struct Body {
    response: Response,
    carry: Bytes,
    declared: bool,
}

impl Body {
    fn new(response: Response, declared: bool) -> Self {
        Self {
            response,
            carry: Bytes::new(),
            declared,
        }
    }

    async fn next(&mut self) -> Result<Option<Bytes>, Stop> {
        if !self.carry.is_empty() {
            return Ok(Some(std::mem::take(&mut self.carry)));
        }
        self.response
            .chunk()
            .await
            .map_err(|error| Stop::fail("fetch_failed", transport_text(error), true))
    }

    fn early_end(&self, wanted: u64, got: u64) -> Stop {
        if self.declared {
            Stop::fail(
                "fetch_failed",
                format!("来源连接提前结束，只收到 {got}/{wanted} 字节"),
                true,
            )
        } else {
            Stop::fail(
                "source_changed",
                format!("来源比已登记的大小短（缺 {} 字节）", wanted - got),
                false,
            )
        }
    }

    /// 读出并丢弃 `len` 字节（租约里已落定的分片）。读过的每一块都算活动：续传时要跳过的前缀可能很大，
    /// 不能被当成「长时间没有任何进展」。
    async fn skip(&mut self, len: u64, shared: &Shared) -> Result<(), Stop> {
        let mut left = len;
        while left > 0 {
            let Some(chunk) = self.next().await? else {
                return Err(self.early_end(len, len - left));
            };
            let take = usize::try_from(left).map_or(chunk.len(), |left| chunk.len().min(left));
            self.carry = chunk.slice(take..);
            left -= take as u64;
            shared.activity.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    /// 读 `len` 字节写进 `writer`。失败时把这次已经计入进度的字节扣回去（调用方要么放弃这一片，要么整个任务失败）。
    async fn read_into(
        &mut self,
        writer: &mut StagedWriter,
        len: u64,
        shared: &Shared,
    ) -> Result<(), Stop> {
        let mut counted = 0u64;
        let result = self.fill(writer, len, shared, &mut counted).await;
        if result.is_err() {
            shared.fetched.fetch_sub(counted, Ordering::SeqCst);
        }
        result
    }

    async fn fill(
        &mut self,
        writer: &mut StagedWriter,
        len: u64,
        shared: &Shared,
        counted: &mut u64,
    ) -> Result<(), Stop> {
        let mut left = len;
        while left > 0 {
            let Some(chunk) = self.next().await? else {
                return Err(self.early_end(len, len - left));
            };
            let take = usize::try_from(left).map_or(chunk.len(), |left| chunk.len().min(left));
            writer
                .write(chunk.split_at(take).0)
                .await
                .map_err(|error| io_stop("写入暂存文件失败", &error))?;
            self.carry = chunk.slice(take..);
            left -= take as u64;
            shared.fetched.fetch_add(take as u64, Ordering::SeqCst);
            *counted += take as u64;
        }
        Ok(())
    }

    /// 预期的字节都读完之后流必须正好结束。
    async fn finish(&mut self, size: u64) -> Result<(), Stop> {
        match self.next().await? {
            None => Ok(()),
            Some(_) => Err(Stop::fail(
                "source_changed",
                format!("来源比已登记的 {size} 字节长"),
                false,
            )),
        }
    }
}

/// 读一片：先向账本预留（拿不到就不读 socket），再写暂存文件，返回暂存槽与接收哈希。
async fn read_part(
    ctx: &Ctx,
    body: &mut Body,
    number: u32,
    len: u64,
) -> Result<(Slot, [u8; 32]), Stop> {
    let slot = Slot::new(ctx.part_path(number), ctx.reserve(len).await?);
    let mut writer = StagedWriter::create(slot.path(), true)
        .await
        .map_err(|error| io_stop("创建暂存文件失败", &error))?;
    body.read_into(&mut writer, len, &ctx.shared).await?;
    let (_, hash) = writer
        .finish()
        .await
        .map_err(|error| io_stop("写入暂存文件失败", &error))?;
    let hash = hash.ok_or_else(|| Stop::fail("internal", "暂存写入器没有给出接收哈希", true))?;
    Ok((slot, hash))
}

async fn run_sequential(
    ctx: &Arc<Ctx>,
    size: u64,
    part_bytes: u64,
    done: &BTreeSet<u32>,
    mut body: Body,
    tasks: &mut Tasks,
) -> Result<(), Stop> {
    for number in 1..=parts::part_count(size, part_bytes) {
        let (start, end) = parts::part_range(number, size, part_bytes);
        let len = end - start;
        if done.contains(&number) {
            with_uploads(body.skip(len, &ctx.shared), tasks).await?;
            continue;
        }
        while tasks.len() >= WINDOW_PARTS {
            if let Some(joined) = tasks.join_next().await {
                settle(joined)?;
            }
        }
        let (slot, hash) = with_uploads(read_part(ctx, &mut body, number, len), tasks).await?;
        tasks.spawn(upload_staged(Arc::clone(ctx), number, len, slot, hash));
    }
    with_uploads(body.finish(size), tasks).await?;
    while let Some(joined) = tasks.join_next().await {
        settle(joined)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 长度未知模式
// ---------------------------------------------------------------------------

/// 给缓冲文件的预留追加到至少 `needed` 字节：先按步长要，放不下再按实际缺口要；此刻被别的任务占着就排队等
/// （先来先服务，已有的预留不变；等待期间不读 socket，TCP 背压让来源停手），等待算「在等账本」，没有真进展
/// 满 [`LEDGER_WAIT_MAX`] 由 [`Watch`] 以可重试的 `disk_busy` 放弃。只有账本的总容量本身放不下才是不可重试的
/// `unknown_size_too_large`。
async fn grow_buffer(
    shared: &Shared,
    cancel: &CancellationToken,
    slot: &mut Slot,
    needed: u64,
    read: u64,
) -> Result<(), Stop> {
    let deficit = needed.saturating_sub(slot.reserved());
    let step = deficit.max(UNKNOWN_GROW_STEP);
    let mut grown = slot.grow(step);
    if grown.is_err() && step > deficit {
        grown = slot.grow(deficit);
    }
    match grown {
        Ok(()) => Ok(()),
        Err(ReserveError::Busy { .. }) => {
            let _waiting = CounterGuard::enter(&shared.waiting);
            slot.grow_wait(deficit, cancel)
                .await
                .map_err(|error| grow_stop(error, read))
        }
        Err(error) => Err(grow_stop(error, read)),
    }
}

/// 追加预留失败 -> 任务停止原因：账本总容量放不下是来源太大（不可重试），其余同 [`reserve_stop`]。
fn grow_stop(error: ReserveError, read: u64) -> Stop {
    match error {
        ReserveError::ExceedsCapacity { .. } => Stop::fail(
            "unknown_size_too_large",
            format!(
                "来源没有声明长度，已读取 {read} 字节仍未结束，节点磁盘账本给不出更多: {error}"
            ),
            false,
        ),
        other => reserve_stop(other),
    }
}

async fn run_unknown(
    ctx: &Arc<Ctx>,
    mut response: Response,
    name: &str,
    validator: Option<&str>,
    tasks: &mut Tasks,
) -> Result<u64, Stop> {
    let path = ctx.relay_dir.join("buffer");
    let first = UNKNOWN_GROW_STEP.min(ctx.env.ledger.capacity());
    let mut slot = Slot::new(path.clone(), ctx.reserve(first).await?);
    let mut writer = StagedWriter::create(&path, false)
        .await
        .map_err(|error| io_stop("创建缓冲文件失败", &error))?;
    let mut written = 0u64;
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) => return Err(Stop::fail("fetch_failed", transport_text(error), true)),
        };
        let end = written.saturating_add(chunk.len() as u64);
        if end > MAX_FILE_BYTES {
            return Err(Stop::fail(
                "unknown_size_too_large",
                format!("来源没有声明长度，已读取 {written} 字节仍未结束，超过单文件上限 1 TiB"),
                false,
            ));
        }
        if end > slot.reserved() {
            grow_buffer(&ctx.shared, &ctx.env.cancel, &mut slot, end, written).await?;
        }
        writer
            .write(&chunk)
            .await
            .map_err(|error| io_stop("写入缓冲文件失败", &error))?;
        written = end;
        ctx.shared
            .fetched
            .fetch_add(chunk.len() as u64, Ordering::SeqCst);
    }
    drop(response);
    let (size, _) = writer
        .finish()
        .await
        .map_err(|error| io_stop("写入缓冲文件失败", &error))?;
    // 长度现在已知：多预留的部分立刻还给账本，再登记、按片上传。
    slot.shrink_to(size);
    register(ctx, name, size, validator, None).await?;
    ctx.shared.total.store(size, Ordering::SeqCst);

    let part_bytes = parts::part_bytes(size, ctx.env.min_part_bytes);
    let slot = Arc::new(slot);
    for number in 1..=parts::part_count(size, part_bytes) {
        while tasks.len() >= WINDOW_PARTS {
            if let Some(joined) = tasks.join_next().await {
                settle(joined)?;
            }
        }
        let (start, end) = parts::part_range(number, size, part_bytes);
        let ctx = Arc::clone(ctx);
        let slot = Arc::clone(&slot);
        tasks.spawn(async move {
            match upload_part(&ctx, number, slot.path(), start, end, None).await? {
                Uploaded::Done(uploaded) => {
                    ctx.record_part(number, end - start, uploaded);
                    Ok(())
                }
                Uploaded::Corrupt(reason) => Err(corrupt_stop(number, &reason)),
            }
        });
    }
    while let Some(joined) = tasks.join_next().await {
        settle(joined)?;
    }
    // 上传任务都收完了：缓冲文件（可能有几百 GiB）在这里异步删掉，免得 `Slot` 的同步 `Drop` 在 tokio 工作线程上
    // 阻塞；`Drop` 只作为出错 / 被取消时的兜底。
    if let Ok(slot) = Arc::try_unwrap(slot) {
        slot.discard().await;
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::DiskLedger;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn pending_parts_skip_the_ones_the_lease_already_has() {
        let done: BTreeSet<u32> = [1, 3].into_iter().collect();
        // 5 片：40 MiB / 8 MiB。
        assert_eq!(pending_parts(40 * MIB, 8 * MIB, &done), vec![2, 4, 5]);
        assert_eq!(
            pending_parts(40 * MIB, 8 * MIB, &BTreeSet::new()),
            vec![1, 2, 3, 4, 5]
        );
        let all: BTreeSet<u32> = (1..=5).collect();
        assert!(pending_parts(40 * MIB, 8 * MIB, &all).is_empty());
        // 空文件没有分片。
        assert!(pending_parts(0, 8 * MIB, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn settled_bytes_count_only_real_parts_and_use_the_short_tail() {
        // 33 MiB / 16 MiB：片 1、2 各 16 MiB，片 3 只有 1 MiB。
        let done: BTreeSet<u32> = [1, 3, 0, 9].into_iter().collect();
        assert_eq!(settled_bytes(33 * MIB, 16 * MIB, &done), 17 * MIB);
    }

    fn lease_file(idx: u32) -> LeasedFile {
        LeasedFile {
            idx,
            path: format!("f{idx}"),
            size: 9,
            upload_id: None,
            done_parts: Vec::new(),
            done: false,
            part_bytes: None,
            validator: None,
        }
    }

    #[test]
    fn registered_files_line_up_by_index_for_one_or_two_tracks() {
        // 首次租约（清单为空）：每轨都还没登记。
        let fresh = registered_files(&[], 2).unwrap();
        assert_eq!(fresh.len(), 2);
        assert!(fresh.iter().all(Option::is_none));
        // 续租：按序号对位，与下发顺序无关。
        let files = [lease_file(1), lease_file(0)];
        let slots = registered_files(&files, 2).unwrap();
        assert_eq!(slots[0].map(|file| file.idx), Some(0));
        assert_eq!(slots[1].map(|file| file.idx), Some(1));
        assert_eq!(
            registered_files(&[lease_file(0)], 1).unwrap()[0].map(|file| file.idx),
            Some(0)
        );
        // 清单与来源的轨数对不上、序号缺口 / 重复 / 越界：来源结构变了。
        for (files, tracks) in [
            (vec![lease_file(0)], 2),
            (vec![lease_file(0), lease_file(1)], 1),
            (vec![lease_file(0), lease_file(0)], 2),
            (vec![lease_file(1)], 1),
            (vec![lease_file(0), lease_file(2)], 2),
        ] {
            assert!(
                matches!(
                    registered_files(&files, tracks),
                    Err(Stop::Fail {
                        code: "source_changed",
                        retryable: false,
                        ..
                    })
                ),
                "{} 个文件 / {tracks} 轨",
                files.len()
            );
        }
    }

    #[test]
    fn the_audio_file_is_renamed_only_when_both_tracks_derive_the_same_name() {
        assert_eq!(audio_file_name("v.mp4", "a.m4a"), "a.m4a");
        assert_eq!(audio_file_name("file.bin", "file.bin"), "file.audio.bin");
        assert_eq!(audio_file_name("File.BIN", "file.bin"), "file.audio.bin");
        assert_eq!(audio_file_name("a.tar.gz", "a.tar.gz"), "a.tar.audio.gz");
        assert_eq!(audio_file_name("video", "video"), "video.audio");
        assert_eq!(audio_file_name(".hidden", ".hidden"), ".hidden.audio");
    }

    #[test]
    fn progress_bytes_include_settled_parts_and_never_exceed_the_total() {
        let shared = Shared::new();
        assert_eq!(shared.total(), None);
        shared.settled.store(10, Ordering::SeqCst);
        shared.fetched.store(5, Ordering::SeqCst);
        assert_eq!(shared.bytes_done(), 15);
        shared.total.store(12, Ordering::SeqCst);
        assert_eq!(shared.bytes_done(), 12);
        assert_eq!(shared.total(), Some(12));
    }

    fn aged_watch() -> Watch {
        let mut watch = Watch::new();
        watch.last_activity = Instant::now()
            .checked_sub(Duration::from_secs(1000))
            .unwrap();
        watch
    }

    #[test]
    fn activity_watch_treats_waiting_for_the_ledger_as_progress() {
        let shared = Shared::new();
        let mut watch = aged_watch();
        watch.observe([&shared]);
        assert!(
            watch.last_activity.elapsed() > Duration::from_secs(900),
            "没有任何动静就保持旧时间"
        );
        shared.waiting.fetch_add(1, Ordering::SeqCst);
        watch.observe([&shared]);
        assert!(watch.last_activity.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn parts_in_flight_to_object_storage_are_never_a_stall() {
        let shared = Shared::new();
        let mut watch = aged_watch();
        assert!(matches!(
            watch.verdict(STALL_TIMEOUT, LEDGER_WAIT_MAX),
            Some(Stop::Fail {
                code: "stalled",
                retryable: false,
                ..
            })
        ));
        // 上传里（含排队等全局 PUT 名额）：PUT 自带超时，可以比停滞上限还长。
        let guard = CounterGuard::enter(&shared.uploading);
        watch.observe([&shared]);
        assert!(watch.verdict(STALL_TIMEOUT, LEDGER_WAIT_MAX).is_none());
        drop(guard);
        assert_eq!(shared.uploading.load(Ordering::SeqCst), 0, "RAII 归还");
    }

    #[test]
    fn waiting_on_the_ledger_without_real_progress_gives_up_after_the_cap() {
        let shared = Shared::new();
        let mut watch = Watch::new();
        shared.waiting.fetch_add(1, Ordering::SeqCst);
        watch.observe([&shared]);
        // 只在等账本：没到上限不算停滞，也不放弃。
        assert!(watch.verdict(STALL_TIMEOUT, LEDGER_WAIT_MAX).is_none());
        // 到了上限：可重试的 disk_busy（别的节点的盘也许有空），而不是不可重试的 stalled。
        assert!(matches!(
            watch.verdict(STALL_TIMEOUT, Duration::ZERO),
            Some(Stop::Fail {
                code: "disk_busy",
                retryable: true,
                ..
            })
        ));
        // 有真进展（取到新字节）就重新计时。
        shared.fetched.fetch_add(1, Ordering::SeqCst);
        watch.observe([&shared]);
        assert!(watch.ledger_wait_since.is_none());
        assert!(watch.verdict(STALL_TIMEOUT, Duration::ZERO).is_none());
        // 不再等账本：计时清空。
        shared.waiting.fetch_sub(1, Ordering::SeqCst);
        watch.observe([&shared]);
        assert!(watch.verdict(STALL_TIMEOUT, Duration::ZERO).is_none());
    }

    fn response_of(body: Vec<u8>) -> Response {
        Response::from(axum::http::Response::new(body))
    }

    #[tokio::test]
    async fn skipping_the_already_done_prefix_of_a_resume_counts_as_activity() {
        let shared = Shared::new();
        let mut body = Body::new(response_of(vec![7u8; 100]), true);
        body.skip(60, &shared).await.unwrap();
        assert!(shared.activity.load(Ordering::SeqCst) >= 1);
        assert_eq!(body.carry.len(), 40, "跨分片边界多出的部分留给下一片");
        // 没有新取到的字节、也没有完成的分片，只有跳过：主循环不能把它当成停滞。
        assert_eq!(shared.fetched.load(Ordering::SeqCst), 0);
        let mut watch = aged_watch();
        watch.observe([&shared]);
        assert!(watch.verdict(STALL_TIMEOUT, LEDGER_WAIT_MAX).is_none());
    }

    #[test]
    fn resume_checks_the_registered_validator_against_the_probe() {
        let file = |validator: Option<&str>| LeasedFile {
            idx: 0,
            path: "a".to_owned(),
            size: 9,
            upload_id: None,
            done_parts: vec![1],
            done: false,
            part_bytes: None,
            validator: validator.map(str::to_owned),
        };
        // 登记时没有校验器（来源没给、或服务端没存）：照旧只核对大小。
        assert!(check_validator(Some(&file(None)), None).is_ok());
        assert!(check_validator(Some(&file(None)), Some("etag:\"v2\"")).is_ok());
        assert!(check_validator(None, Some("etag:\"v2\"")).is_ok());
        // 登记过：必须对上。
        let registered = file(Some("etag:\"v1\""));
        assert!(check_validator(Some(&registered), Some("etag:\"v1\"")).is_ok());
        for current in [
            Some("etag:\"v2\""),
            Some("lm:Sun, 06 Nov 1994 08:49:37 GMT"),
            None,
        ] {
            assert!(
                matches!(
                    check_validator(Some(&registered), current),
                    Err(Stop::Fail {
                        code: "source_changed",
                        retryable: false,
                        ..
                    })
                ),
                "{current:?}"
            );
        }
    }

    #[tokio::test]
    async fn throttle_halves_to_a_floor_of_one_and_recovers_after_successes() {
        let throttle = Throttle::new(8);
        assert_eq!(throttle.limit(), 8);
        throttle.throttled();
        assert_eq!(throttle.limit(), 4);
        throttle.throttled();
        throttle.throttled();
        assert_eq!(throttle.limit(), 1);
        throttle.throttled();
        assert_eq!(throttle.limit(), 1, "最少 1");
        for _ in 0..RECOVER_AFTER_SUCCESSES - 1 {
            throttle.succeeded();
        }
        assert_eq!(throttle.limit(), 1);
        throttle.succeeded();
        assert_eq!(throttle.limit(), 2);
        // 一次限流清掉连续成功计数。
        for _ in 0..RECOVER_AFTER_SUCCESSES - 1 {
            throttle.succeeded();
        }
        throttle.throttled();
        throttle.succeeded();
        assert_eq!(throttle.limit(), 1);
    }

    #[tokio::test]
    async fn throttle_never_hands_out_more_permits_than_the_limit() {
        let throttle = Throttle::new(2);
        let cancel = CancellationToken::new();
        let first = throttle.acquire(&cancel).await.unwrap();
        let second = throttle.acquire(&cancel).await.unwrap();
        // 第三个必须等。
        let waiting =
            tokio::time::timeout(Duration::from_millis(50), throttle.acquire(&cancel)).await;
        assert!(waiting.is_err());
        drop(first);
        let third = tokio::time::timeout(Duration::from_secs(1), throttle.acquire(&cancel))
            .await
            .unwrap();
        assert!(third.is_some());
        drop(second);
    }

    #[tokio::test]
    async fn throttle_wait_is_cancellable_and_a_lowered_limit_applies_to_new_permits() {
        let throttle = Throttle::new(2);
        let cancel = CancellationToken::new();
        let held = throttle.acquire(&cancel).await.unwrap();
        throttle.throttled();
        assert_eq!(throttle.limit(), 1);
        // 上限已降到 1 而 1 个名额在外：新的请求要等。
        let waiter = {
            let throttle = Arc::clone(&throttle);
            let cancel = cancel.clone();
            tokio::spawn(async move { throttle.acquire(&cancel).await.is_none() })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        cancel.cancel();
        assert!(waiter.await.unwrap(), "取消后等待者拿到 None");
        drop(held);
    }

    fn unknown_shared() -> (Shared, CancellationToken) {
        (Shared::new(), CancellationToken::new())
    }

    #[tokio::test]
    async fn unknown_size_buffer_grows_in_steps_and_stops_at_the_ledger_capacity() {
        let ledger = DiskLedger::new(40 * MIB);
        let dir = tempfile::tempdir().unwrap();
        let (shared, cancel) = unknown_shared();
        let mut slot = Slot::new(
            dir.path().join("buffer"),
            ledger.try_reserve(16 * MIB).unwrap(),
        );
        // 还没超过预留就不会被调用；超过 1 字节按一个步长（16 MiB）追加。
        grow_buffer(&shared, &cancel, &mut slot, 16 * MIB + 1, 16 * MIB)
            .await
            .unwrap();
        assert_eq!(slot.reserved(), 32 * MIB);
        // 一整步放不下（32 + 16 > 40）：退回按实际缺口追加，直到用满账本。
        grow_buffer(&shared, &cancel, &mut slot, 33 * MIB, 32 * MIB)
            .await
            .unwrap();
        assert_eq!(slot.reserved(), 33 * MIB);
        grow_buffer(&shared, &cancel, &mut slot, 40 * MIB, 39 * MIB)
            .await
            .unwrap();
        assert_eq!(slot.reserved(), 40 * MIB);
        // 账本总量放不下：不可重试的 unknown_size_too_large，消息带已读字节数，不排队。
        let error = grow_buffer(&shared, &cancel, &mut slot, 40 * MIB + 1, 40 * MIB)
            .await
            .unwrap_err();
        match error {
            Stop::Fail {
                code,
                message,
                retryable,
                ..
            } => {
                assert_eq!(code, "unknown_size_too_large");
                assert!(!retryable);
                assert!(message.contains(&(40 * MIB).to_string()), "{message}");
            }
            other => panic!("unexpected stop: {other:?}"),
        }
        assert_eq!(ledger.reserved(), 40 * MIB, "失败不改变已有预留");
        assert_eq!(ledger.waiters(), 0);
        assert_eq!(shared.waiting.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn unknown_size_buffer_waits_for_what_other_tasks_hold_instead_of_failing() {
        let ledger = DiskLedger::new(40 * MIB);
        let dir = tempfile::tempdir().unwrap();
        let (shared, cancel) = unknown_shared();
        let other = ledger.try_reserve(30 * MIB).unwrap();
        let mut slot = Slot::new(
            dir.path().join("buffer"),
            ledger.try_reserve(8 * MIB).unwrap(),
        );
        {
            let wait = grow_buffer(&shared, &cancel, &mut slot, 20 * MIB, 8 * MIB);
            tokio::pin!(wait);
            // 账本总量够、只是此刻被别人占着：排队等，既不失败，也算「在等账本」（主循环据此不判停滞）。
            assert!(
                tokio::time::timeout(Duration::from_millis(50), &mut wait)
                    .await
                    .is_err()
            );
            assert_eq!(shared.waiting.load(Ordering::SeqCst), 1);
            assert_eq!(ledger.waiters(), 1);
            drop(other);
            wait.await.unwrap();
        }
        assert_eq!(slot.reserved(), 20 * MIB);
        assert_eq!(shared.waiting.load(Ordering::SeqCst), 0);
        assert_eq!(ledger.waiters(), 0);
    }

    #[tokio::test]
    async fn unknown_size_buffer_wait_is_cancellable_and_keeps_the_existing_reservation() {
        let ledger = DiskLedger::new(40 * MIB);
        let dir = tempfile::tempdir().unwrap();
        let (shared, cancel) = unknown_shared();
        let _other = ledger.try_reserve(30 * MIB).unwrap();
        let mut slot = Slot::new(
            dir.path().join("buffer"),
            ledger.try_reserve(8 * MIB).unwrap(),
        );
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            trigger.cancel();
        });
        let stop = grow_buffer(&shared, &cancel, &mut slot, 20 * MIB, 8 * MIB)
            .await
            .unwrap_err();
        assert!(matches!(stop, Stop::Canceled), "{stop:?}");
        assert_eq!(slot.reserved(), 8 * MIB);
        assert_eq!(ledger.waiters(), 0);
    }
}
