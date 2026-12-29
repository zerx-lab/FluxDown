//! 单个分段 worker：请求、重试与写入。

use super::CHUNK_STALL_TIMEOUT;
use super::CHUNK_STALL_TIMEOUT_HOSTILE;
use super::DB_SAVE_INTERVAL_SECS;
use super::GenerationEvidence;
use super::MAX_RETRIES;
use super::PINNED_NODE_MAX_RETRIES;
use super::ProvisionalSegmentProgress;
use super::SegState;
use super::file_sync::FileSyncGate;
use super::file_sync::buf_writer_capacity_for_segment;
use super::is_http_400;
use super::record_single_conn_domain_persist;
use super::report::ReportScope;
use super::report::SegmentByteCounts;
use super::report::update_seg_state;
use super::request_path::RequestPath;
use super::seg_state_pos;
use super::split::LiveSegment;
use super::split::rebuild_seg_states;
use super::sys_fast_release;
use crate::cdn::NodePool;
use crate::db::Db;
use crate::error::DownloadError;
use crate::error::RangeRejection;
use crate::http_exchange::Rejection;
use crate::http_exchange::is_disk_full;
use crate::http_exchange::is_range_not_satisfiable;
use crate::http_exchange::is_server_rejection;
use crate::http_request::RequestTrace;
use crate::job::SegmentProgressInfo;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::speed_limiter::SpeedLimiter;
use crate::temp_file_guard::TempFileGuard;
use futures_util::StreamExt;
use reqwest::Client;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use tokio::fs::OpenOptions;
use tokio::io::AsyncSeekExt;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Range 能力裁决（`range_verdict: AtomicU8` 的取值）。
/// hint 模式（probe 被跳过、Range 从未验证）从 UNKNOWN 起步：首连接发不带
/// Range 的 plain GET，从首响应学习——206 或 `Accept-Ranges: bytes` 直接判
/// 支持，`Accept-Ranges: none` 是明确拒绝、直接判不支持；200 且未宣告
/// `Accept-Ranges` 时，若下载持续了 [`HINT_PROBE_DELAY`] 且剩余时间仍长，
/// 补发【恰好一次】`Range: bytes=0-0` 探针（见
/// [`probe_hint_range_support`]），206 才判支持；很快就能下完的任务不探测，
/// 按不支持处理。探针与首段 body 读取并发
/// 进行（PROBING 期间裁决未定，ramp 不放行任何带 Range 的分段），首流不
/// 等探针。裁决前除这一次 1 字节探针外绝不发出任何带 Range 的请求——
/// 配额型端点（fnOS multiple-download）对 bounded Range 一律 400 且
/// 【作废 token】（实测），一次 Range 风暴 = 任务判死。
///
/// 取舍：对「任何 Range 请求都作废 token」的
/// 端点，这一次探针同样可能作废 token。已建立的 plain GET 流不受影响、
/// 不间断下载照常单流下完；但探针之后暂停再 resume（或首流中途断开
/// 重连）可能因 token 已作废而失败——这是修复「不宣告 Accept-Ranges 的
/// CDN 被误判单流」必须付的代价，因为不发 Range 请求就无从区分两者。
/// 探针每【次运行】至多一次：判不支持的任务 range_verified 仍为假，
/// resume 时会再探一次。probe/resume 路径直接以 SUPPORTED 起步。
pub(super) const RANGE_VERDICT_UNKNOWN: u8 = 0;

pub(super) const RANGE_VERDICT_SUPPORTED: u8 = 1;

pub(super) const RANGE_VERDICT_UNSUPPORTED: u8 = 2;

/// 一次性探针已发出、裁决未到。CAS 占位保证每任务至多一个探针在途，
/// 其余 worker 见到 PROBING 不再重复探针、也不提前裁决。
pub(super) const RANGE_VERDICT_PROBING: u8 = 3;

/// 首响应未宣告 Range 能力时，等首段流跑这么久再决定是否探测。
const HINT_PROBE_DELAY: Duration = Duration::from_secs(2);

/// 按当前速度预计剩余不足这么久就不探测：多段省不下多少时间，不值得冒
/// 作废 token 的风险。
const HINT_PROBE_MIN_REMAINING: Duration = Duration::from_secs(10);

/// 各段合计的（已下载，剩余）字节数。
fn hint_progress(seg_states: &StdMutex<Vec<SegmentProgressInfo>>) -> Option<(i64, i64)> {
    let states = seg_states.lock().ok()?;
    Some(states.iter().fold((0, 0), |(done, left), s| {
        let len = s.end_byte - s.start_byte + 1;
        (
            done + s.downloaded_bytes,
            left + (len - s.downloaded_bytes).max(0),
        )
    }))
}

/// `elapsed` 内下载了 `moved` 字节、还剩 `left` 字节时，是否值得发探针。
fn hint_probe_worthwhile(moved: i64, left: i64, elapsed: Duration) -> bool {
    left > 0
        && left as f64 * elapsed.as_secs_f64()
            > moved.max(0) as f64 * HINT_PROBE_MIN_REMAINING.as_secs_f64()
}

/// Below this threshold the existing fallback can discard the partial file.
/// A deeper checkpoint is kept until a full-stream replacement is verified.
/// This never classifies HTTP connection/rate-limit rejections as ignored Range.
pub(super) const RANGE_FAMILY_DISCARD_MAX: i64 = 8 * 1024 * 1024;

pub(super) const RETRY_BASE_DELAY: Duration = Duration::from_secs(2);

/// 一次失败的尝试至少落盘这么多字节，才算「有实质进展」而重置段内重试预算。
pub(super) const RETRY_PROGRESS_RESET_BYTES: i64 = 256 * 1024;

/// 段内瞬时失败总次数上限 = 重试预算 × 该倍数（进展重置预算时也不清零），
/// 防止涓流服务器让单段无限重连。
pub(super) const RETRY_TOTAL_CEILING_FACTOR: u32 = 4;

/// 一次段内失败所适用的重试预算。
///
/// - 非 SYS 租约（钉定节点 / 备选路径）：恒 [`PINNED_NODE_MAX_RETRIES`]，失败
///   快速上抛交给节点池切换；
/// - SYS 租约默认 [`MAX_RETRIES`]（单路径时段内重试是唯一自愈手段）。具备
///   快放手资格（`fast_release`）且本次是传输层失败时收紧为
///   [`PINNED_NODE_MAX_RETRIES`]——节点池会改道接手，坐等 ~80s 退避只会拖死
///   已坏的路径。HTTP 类瞬时错误（503 等）换路修不好，保持原预算，不因
///   Auto 降低容错。
pub(super) fn segment_retry_budget(
    attributable_lease: bool,
    fast_release: bool,
    transport_error: bool,
) -> u32 {
    if attributable_lease || (fast_release && transport_error) {
        PINNED_NODE_MAX_RETRIES
    } else {
        MAX_RETRIES
    }
}

// ---------------------------------------------------------------------------
// Worker ↔ Coordinator messages
// ---------------------------------------------------------------------------

/// Sent by a worker to the coordinator when its segment finishes or fails.
pub(super) enum WorkerEvent {
    /// A failed segment attempt is entering backoff for another request.
    Retrying {
        seg_index: i32,
        attempt: u32,
        error: String,
    },
    /// Segment completed successfully.
    Done {
        worker_id: usize,
        seg_index: i32,
        downloaded_bytes: i64,
    },
    /// Segment failed after all retries.
    Failed {
        #[allow(dead_code)]
        worker_id: usize,
        seg_index: i32,
        error: DownloadError,
    },
    /// 分段被 coordinator 完成时间抢占（[`NodePool::preempt`]）：worker 已在
    /// 取消分支刷盘并把进度写入共享 seg_states，本 worker 保活等待新派工。
    Preempted { worker_id: usize, seg_index: i32 },
    /// hint 模式首连接的 Range 能力裁决（每任务恰好一次，见
    /// [`RANGE_VERDICT_UNKNOWN`]）。`supports_range == false` 时 coordinator
    /// 必须立即把 Pending 段吸收进开放式首段（不能等 ramp tick——LAN 上首段
    /// 预算可能在 2s 内跑完，Done 后就没有活流可吸收了）。
    RangeVerdict { supports_range: bool },
    /// open-ended 首段首响应通过校验，机队可立即释放，不必等下一个 ramp tick。
    /// 仅在 `assignment.open_ended` 且本 worker 尚未发过时发送一次。
    OpenEndedEstablished,
}

/// Sent by the coordinator to a worker to assign work.
pub(super) struct WorkerAssignment {
    pub(super) seg_index: i32,
    pub(super) seg_start: i64,
    pub(super) actual_start: i64,
    pub(super) seg_end: i64,
    /// 开放式首段：Range 头用 `bytes={actual_start}-`（不带终点），服务器把
    /// 响应流一直送到文件末尾，worker 按共享 seg_states 的 end_byte 预算截断。
    /// 仅从字节 0 起始的初始派工置 true——配额型端点（fnOS multiple-download
    /// 的 token 请求次数配额）拒绝其余连接时，coordinator 可把右侧 Pending 段
    /// 并入本段，复用这条已建立的流下完整个文件，无需任何新请求。
    pub(super) open_ended: bool,
    /// hint 模式（Range 未经验证）的首连接：完全不带 Range/If-Range 头的
    /// plain GET。仅与 `open_ended` 同真（从字节 0 起的初始派工）；响应 200
    /// 走与开放式 200 相同的"直接采用 + 预算截断"路径。
    pub(super) no_range: bool,
}

/// spawn_worker 所需共享句柄的集合，支持事件循环中途（ramp-up 扩容）动态增开
/// worker——启动时与扩容时走完全相同的 spawn 路径，避免两处参数漂移。
///
/// 注意：持有一个 `event_tx` clone 意味着 worker 事件 channel 在整个事件循环
/// 期间不会因"所有 worker 退出"而关闭（`event_rx.recv()` 的 `None` 分支变为
/// 防御性代码）。所有退出路径均由显式条件覆盖：all_done / cancel / 致命错误
/// break / 串行模式的 any_alive 检查。
pub(super) struct WorkerSpawnCtx {
    pub(super) event_tx: mpsc::Sender<WorkerEvent>,
    pub(super) task_id: String,
    pub(super) url: String,
    pub(super) dest: PathBuf,
    pub(super) temp_file_guard: TempFileGuard,
    pub(super) planned_total: Arc<AtomicI64>,
    pub(super) size_is_estimate: bool,
    pub(super) first_validators: Arc<StdMutex<Option<(String, String)>>>,
    pub(super) nodes: Arc<NodePool>,
    pub(super) worker_cancel: CancellationToken,
    pub(super) conn_sensitive: Arc<AtomicBool>,
    pub(super) reconnect_hostile: Arc<AtomicBool>,
    pub(super) range_verdict: Arc<AtomicU8>,
    pub(super) byte_counts: Arc<SegmentByteCounts>,
    pub(super) generation_evidence: Arc<GenerationEvidence>,
    pub(super) request_path: Arc<RequestPath>,
    pub(super) seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    pub(super) db: Db,
    pub(super) speed_limiter: SpeedLimiter,
    pub(super) spec: Arc<crate::http_exchange::DownloadSpec>,
    pub(super) etag: String,
    pub(super) last_modified: String,
    pub(super) sync_gate: FileSyncGate,
    /// worker 周期 durable 进度（seg_index → 段内已 fsync 覆盖字节）；coordinator 批量落库。
    pub(super) durable_progress: Arc<StdMutex<HashMap<i32, i64>>>,
    pub(super) scope: ReportScope,
    pub(super) spawn_gen: i64,
}

/// hint 模式（无 probe 基线）的跨段版本一致性检查。
///
/// probe 被跳过时（浏览器扩展 hint 保护一次性签名 URL），`expected_etag` /
/// `expected_last_modified` 均为空，do_segment 的常规版本守卫恒不生效——多段间
/// 没有任何版本一致性保障：文件在下载中途被【替换】会拼出新旧混合的损坏文件。
/// 本函数以【第一个 206 响应】携带的 (ETag, Last-Modified) 为基线（latch），后续
/// 所有段（含就地扩容追加的尾段）与之比较。
///
/// 比较策略与 probe 路径一致（缺失容忍）：仅当基线与响应【双方均非空】且不等时
/// 判为漂移，返回 `Err(基线)`；CDN 在 206 上剥离 validator（空串）永不比较。
pub(super) fn check_cross_segment_validators(
    first_validators: &StdMutex<Option<(String, String)>>,
    resp_etag: &str,
    resp_lm: &str,
) -> Result<(), (String, String)> {
    let mut guard = match first_validators.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    match guard.as_ref() {
        None => {
            *guard = Some((resp_etag.to_string(), resp_lm.to_string()));
            Ok(())
        }
        Some((base_etag, base_lm)) => {
            let etag_mismatch =
                !base_etag.is_empty() && !resp_etag.is_empty() && base_etag != resp_etag;
            let lm_mismatch = !base_lm.is_empty() && !resp_lm.is_empty() && base_lm != resp_lm;
            if etag_mismatch || lm_mismatch {
                Err((base_etag.clone(), base_lm.clone()))
            } else {
                Ok(())
            }
        }
    }
}

/// 把开放式首段右侧【字节连续且零进度】的 Pending 段全部并入该段。
///
/// DB 先行（单事务）：失败则放弃合并（内存不动），避免内存/DB 段布局分叉。
/// 成功吸收 ≥1 段时置位 `reconnect_hostile`（这条流从此是唯一生命线，掐流
/// 重连必被拒）并重建共享 seg_states。返回吸收的段数。
///
/// 两个调用点：连接级拒绝降级（服务器拒绝新连接但首段流仍活着）与 hint 模式
/// `RangeVerdict { supports_range: false }`（首段 plain GET 流是唯一生命线）。
pub(super) async fn absorb_pending_into_open_stream(
    db: &Db,
    task_id: &str,
    segments: &mut BTreeMap<i32, LiveSegment>,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    open_ended_streaming: Option<i32>,
    reconnect_hostile: &AtomicBool,
) -> usize {
    let Some(open_idx) = open_ended_streaming else {
        return 0;
    };
    let Some(open_end) = segments
        .get(&open_idx)
        .filter(|s| s.state == SegState::Active)
        .map(|s| s.end_byte)
    else {
        return 0;
    };
    let mut new_end = open_end;
    let mut absorbed: Vec<i32> = Vec::new();
    while let Some((idx, end)) = segments
        .values()
        .find(|s| {
            s.state == SegState::Pending && s.downloaded_bytes == 0 && s.start_byte == new_end + 1
        })
        .map(|s| (s.index, s.end_byte))
    {
        new_end = end;
        absorbed.push(idx);
    }
    if absorbed.is_empty() {
        return 0;
    }
    match db
        .persist_merge(task_id, open_idx, new_end, &absorbed)
        .await
    {
        Ok(()) => {
            for idx in &absorbed {
                segments.remove(idx);
            }
            if let Some(seg) = segments.get_mut(&open_idx) {
                seg.end_byte = new_end;
            }
            rebuild_seg_states(segments, seg_states);
            // 吸收合并 = 配额型端点实锤：这条流从此是唯一生命线，重连必被拒。
            // 提高其停滞容忍，禁止轻易掐流。
            reconnect_hostile.store(true, Ordering::Relaxed);
            log_info!(
                "[coordinator] task {} 开放式首段 #{} 吸收 {} 个 Pending 段（新终点 {}），\
                 复用现有连接续流到文件尾",
                task_id,
                open_idx,
                absorbed.len(),
                new_end
            );
            absorbed.len()
        }
        Err(e) => {
            log_info!(
                "[coordinator] task {} persist_merge 失败：{}，放弃合并走常规降级",
                task_id,
                e
            );
            0
        }
    }
}

// ---------------------------------------------------------------------------
// Worker implementation
// ---------------------------------------------------------------------------

/// Spawn a worker task that loops: receive assignment → download segment → report.
///
/// The worker reuses its HTTP client (and thus TCP/TLS connections) across
/// multiple segment assignments — achieving IDM-style connection reuse.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_worker(
    worker_id: usize,
    mut assign_rx: mpsc::Receiver<WorkerAssignment>,
    event_tx: mpsc::Sender<WorkerEvent>,
    task_id: String,
    url: String,
    dest: PathBuf,
    temp_file_guard: TempFileGuard,
    planned_total: Arc<AtomicI64>,
    size_is_estimate: bool,
    first_validators: Arc<StdMutex<Option<(String, String)>>>,
    nodes: Arc<NodePool>,
    cancel_token: CancellationToken,
    conn_sensitive: Arc<AtomicBool>,
    reconnect_hostile: Arc<AtomicBool>,
    range_verdict: Arc<AtomicU8>,
    byte_counts: Arc<SegmentByteCounts>,
    generation_evidence: Arc<GenerationEvidence>,
    request_path: Arc<RequestPath>,
    seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    db: Db,
    speed_limiter: SpeedLimiter,
    spec: Arc<crate::http_exchange::DownloadSpec>,
    etag: String,
    last_modified: String,
    sync_gate: FileSyncGate,
    durable_progress: Arc<StdMutex<HashMap<i32, i64>>>,
    scope: ReportScope,
    spawn_gen: i64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let _temp_file_guard = temp_file_guard;
        // Worker loop: keep accepting assignments until the channel closes.
        while let Some(assignment) = assign_rx.recv().await {
            if cancel_token.is_cancelled() {
                break;
            }

            // 每个 assignment 租借一个节点：段内重试沿用同一租约的 client
            //（keep-alive 连接不丢）；段失败重派后的下一次租借自然避开被
            // 降权/踢除的节点——段间节点切换零新增状态机。开放式首段 /
            // plain GET 是配额型端点的唯一生命线，只允许留在起飞路径。
            // 分段令牌是任务令牌的子令牌：coordinator 完成时间抢占只取消
            // 本段，任务级取消仍一并生效。
            let seg_cancel = cancel_token.child_token();
            let start_downloaded = assignment.actual_start - assignment.seg_start;
            let lease = nodes.lease_for(crate::cdn::node_pool::LeaseRequest {
                seg_index: assignment.seg_index,
                start_downloaded,
                bytes: assignment.seg_end - assignment.actual_start + 1,
                allow_alternates: !assignment.open_ended && !assignment.no_range,
                cancel: seg_cancel.clone(),
            });
            let seg_started = Instant::now();
            // CDN 加速网络：SYS 租约记录本次实际连接的对端（未开启采样时不分配）。
            let sys_peer = nodes
                .sys_sampling()
                .then(|| StdMutex::new(None::<crate::cdn::node_pool::SysPeer>));

            let result = do_segment_with_retry(
                &task_id,
                assignment.seg_index,
                &url,
                &dest,
                assignment.seg_start,
                assignment.actual_start,
                assignment.seg_end,
                assignment.open_ended,
                assignment.no_range,
                // SYS 租约在 Auto 多路径（有存活备选路径、非生命线段）下对传输层
                // 失败快速放手交给节点池改道；段内每次失败的预算按错误类别选取
                // （见 `segment_retry_budget`），钉定节点 / 备选路径恒收紧。
                sys_fast_release(
                    nodes.sys_fallback_available(),
                    assignment.open_ended,
                    assignment.no_range,
                ),
                !lease.is_attributable(),
                lease.client(),
                sys_peer.as_ref(),
                &seg_cancel,
                &conn_sensitive,
                &reconnect_hostile,
                &range_verdict,
                &event_tx,
                &byte_counts,
                &generation_evidence,
                &request_path,
                &planned_total,
                size_is_estimate,
                &first_validators,
                &db,
                &seg_states,
                &speed_limiter,
                &spec,
                &etag,
                &last_modified,
                &sync_gate,
                &durable_progress,
                scope,
                spawn_gen,
            )
            .await;

            // 本租约实际传输字节：成功取返回的段总量，失败/被抢占取取消与
            // 停滞分支刷入共享 seg_states 的进度；减去租约起点即为本租约贡献。
            let final_downloaded = match &result {
                Ok(downloaded) => *downloaded,
                Err(_) => seg_states
                    .lock()
                    .ok()
                    .and_then(|states| {
                        states
                            .iter()
                            .find(|s| s.index == assignment.seg_index)
                            .map(|s| s.downloaded_bytes)
                    })
                    .unwrap_or(start_downloaded),
            };
            let transferred = (final_downloaded - start_downloaded).max(0) as u64;
            nodes.record_transfer(&lease, transferred);

            // 健康度回报：成功为未实测的节点提供初值（≥256KB 段），失败降权/踢除。
            // 取消不回报（非节点信号）。归还（并发额度）由 lease Drop 承担。
            match &result {
                Ok(_) => {
                    nodes.report(&lease, transferred, seg_started.elapsed(), Ok(()));
                    if let Some(cell) = &sys_peer
                        && let Ok(peer) = cell.lock()
                    {
                        nodes.record_sys_sample(
                            &lease,
                            peer.as_ref(),
                            transferred,
                            seg_started.elapsed(),
                        );
                    }
                }
                Err(DownloadError::Cancelled) => {}
                Err(e) => nodes.report(&lease, 0, seg_started.elapsed(), Err(e)),
            }
            let lease_attributable = lease.is_attributable();
            let lease_desc = lease.describe();
            drop(lease);

            match result {
                Ok(downloaded) => {
                    if event_tx
                        .send(WorkerEvent::Done {
                            worker_id,
                            seg_index: assignment.seg_index,
                            downloaded_bytes: downloaded,
                        })
                        .await
                        .is_err()
                    {
                        tracing::debug!("HTTP coordinator event receiver closed");
                        break;
                    }
                }
                Err(DownloadError::Cancelled) if !cancel_token.is_cancelled() => {
                    // 仅本段令牌被取消 = coordinator 完成时间抢占：进度已在
                    // 取消分支刷盘并写入 seg_states；上报后保活等待新派工。
                    if event_tx
                        .send(WorkerEvent::Preempted {
                            worker_id,
                            seg_index: assignment.seg_index,
                        })
                        .await
                        .is_err()
                    {
                        tracing::debug!("HTTP coordinator event receiver closed");
                        break;
                    }
                }
                Err(DownloadError::Cancelled) => {
                    // Don't report — coordinator already knows via cancel_token.
                    break;
                }
                Err(e) => {
                    // TrueSizeLarger 是【可恢复的协调级事件】而非 worker 致命错误：
                    // coordinator 就地扩容后会立刻给本 worker 重新派工，故报告后
                    // 【保活】等待下一个 assignment（coordinator 退休本 worker 或
                    // 结束时关闭 channel，recv 返回 None 自然退出）。其余错误维持
                    // 原语义：报告后退出。
                    //
                    // 多路径池的非 SYS 租约（钉定节点 / 备选路径）上，节点可归因
                    // 错误（连接失败/超时/停滞/validator 不一致/HTTP 拒绝）翻译为
                    // CdnNodeFailed（同为可恢复：coordinator 回收段重派，绝不升级
                    // 为任务失败）。备选路径（代理）另把 Range 失效/错位归因到
                    // 路径本身——代理改写响应不能被误学成源站不支持 Range 并触发
                    // 清盘回退。SYS 租约的错误保持原样——语义与单路径完全一致。
                    // 钉定节点与备选路径同样把 Range 失效/错位归因到节点/路径本身：
                    // 一个坏边缘节点或改写响应的代理不能被学成源站不支持 Range，
                    // 更不能触发清盘回退。
                    let attributable = crate::cdn::is_node_attributable(&e)
                        || (lease_attributable
                            && matches!(
                                e,
                                DownloadError::RangeNotSupported(_)
                                    | DownloadError::RangeMisaligned(_)
                            ));
                    // Auto 多路径：SYS 路径的传输层失败（连接重置/超时/停滞）在
                    // 仍有其它路径存活时同样回收重派——直连被中途阻断时由代理
                    // 接手，而不是整个任务失败。HTTP 状态/校验类错误保持原语义
                    // （源站拒绝学习、清盘回退）。判据是类型化传输失败分类
                    // （Io/Db 永不归类），与 OS 本地化文本无关。
                    let sys_transport_fallback = !lease_attributable
                        && crate::net_failure::classify_download_error(&e).is_some()
                        && nodes.try_sys_transport_fallback();
                    let e = if (lease_attributable && attributable) || sys_transport_fallback {
                        log_info!(
                            "[worker {}] task {} seg {} 节点 {} 可归因失败，翻译为 CdnNodeFailed: {}",
                            worker_id,
                            task_id,
                            assignment.seg_index,
                            lease_desc,
                            e
                        );
                        DownloadError::CdnNodeFailed(format!("node {lease_desc}: {e}"))
                    } else {
                        e
                    };
                    let recoverable = matches!(
                        e,
                        DownloadError::TrueSizeLarger(_) | DownloadError::CdnNodeFailed(_)
                    );
                    if event_tx
                        .send(WorkerEvent::Failed {
                            worker_id,
                            seg_index: assignment.seg_index,
                            error: e,
                        })
                        .await
                        .is_err()
                    {
                        tracing::debug!("HTTP coordinator event receiver closed");
                        break;
                    }
                    if !recoverable {
                        break;
                    }
                }
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Segment download with retry
// ---------------------------------------------------------------------------

/// 等待响应头的上限（只覆盖发出请求到收到响应头，不限制 body 速度）。
pub(super) const RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_secs(30);

/// 吸收合并后的唯一生命线（重连必被拒）：响应头等待更宽容。
pub(super) const RESPONSE_HEADER_TIMEOUT_HOSTILE: Duration = Duration::from_secs(90);

/// Download a single segment with automatic retry on transient failures.
/// Returns the total `downloaded_bytes` for this segment on success.
#[allow(clippy::too_many_arguments)]
pub(super) async fn do_segment_with_retry(
    task_id: &str,
    seg_idx: i32,
    url: &str,
    dest: &Path,
    seg_start: i64,
    mut actual_start: i64,
    mut seg_end: i64,
    open_ended: bool,
    no_range: bool,
    // SYS 租约是否在传输层失败时快速放手（Auto 多路径有存活备选路径、非
    // 生命线段）：为真时传输失败按 PINNED_NODE_MAX_RETRIES 上抛交给节点池
    // 改道；HTTP 类错误不受影响。非 SYS 租约恒按 PINNED_NODE_MAX_RETRIES。
    fast_release: bool,
    sys_lease: bool,
    client: &Client,
    // SYS 租约的对端记录格（CDN 加速网络采样开启时为 Some）。
    sys_peer: Option<&StdMutex<Option<crate::cdn::node_pool::SysPeer>>>,
    cancel: &CancellationToken,
    conn_sensitive: &AtomicBool,
    reconnect_hostile: &AtomicBool,
    range_verdict: &Arc<AtomicU8>,
    event_tx: &mpsc::Sender<WorkerEvent>,
    byte_counts: &SegmentByteCounts,
    generation_evidence: &GenerationEvidence,
    request_path: &RequestPath,
    planned_total: &AtomicI64,
    size_is_estimate: bool,
    first_validators: &StdMutex<Option<(String, String)>>,
    db: &Db,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    speed_limiter: &SpeedLimiter,
    spec: &Arc<crate::http_exchange::DownloadSpec>,
    expected_etag: &str,
    expected_last_modified: &str,
    sync_gate: &FileSyncGate,
    durable_progress: &StdMutex<HashMap<i32, i64>>,
    scope: ReportScope,
    spawn_gen: i64,
) -> Result<i64, DownloadError> {
    let mut attempts = 0u32;
    // 本段累计瞬时失败次数（进展重置预算时也不清零），封顶见 RETRY_TOTAL_CEILING_FACTOR。
    let mut total_failures = 0u32;
    // open-ended 首响应 Established 事件 latch：整段重试生命周期内只发一次。
    let mut open_ended_established_sent = false;

    loop {
        match do_segment(
            task_id,
            seg_idx,
            url,
            dest,
            seg_start,
            actual_start,
            seg_end,
            open_ended,
            no_range,
            sys_lease,
            client,
            sys_peer,
            cancel,
            conn_sensitive,
            reconnect_hostile,
            &mut open_ended_established_sent,
            range_verdict,
            event_tx,
            byte_counts,
            generation_evidence,
            request_path,
            planned_total,
            size_is_estimate,
            first_validators,
            db,
            seg_states,
            speed_limiter,
            spec,
            expected_etag,
            expected_last_modified,
            sync_gate,
            durable_progress,
            scope,
            spawn_gen,
        )
        .await
        {
            Ok(dl) => {
                // 插件 `maxRangeBytes`：一次请求只覆盖一个窗口。段未写满时在段内接着发
                // 下一个窗口（复用连接池），成功的窗口不消耗重试预算、不退避。
                if spec.current().range_window_cap().is_none() {
                    return Ok(dl);
                }
                // 段尾可能已被 coordinator 拆分收窄 / 吸收扩大，以共享状态为准。
                let mut end = seg_end;
                if let Ok(states) = seg_states.lock()
                    && let Some(pos) = seg_state_pos(&states, seg_idx)
                {
                    end = states[pos].end_byte;
                }
                let next = seg_start + dl;
                if next > end {
                    return Ok(dl);
                }
                if next <= actual_start {
                    return Err(DownloadError::Other(format!(
                        "segment {seg_idx} made no progress within a Range window \
                         (at {next}, segment end {end})"
                    )));
                }
                actual_start = next;
                seg_end = end;
                attempts = 0;
            }
            Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
            Err(e @ (DownloadError::UnverifiedSource | DownloadError::UnexpectedHtml(_))) => {
                return Err(e);
            }
            // 文件版本变化：重试必然拿到同样的 200（validator 永不再匹配），且旧数据
            // 已作废。立即返回，让 coordinator 走 Path B → run_download_inner 清空临时
            // 文件 + 重下新版本；绝不当瞬时错误退避重试（那会空烧退避并误入串行降级
            // 死循环，最终以误导性的"服务器拒绝所有连接"报错）。
            Err(e @ DownloadError::VersionChanged(_)) => return Err(e),
            // Range 错位：服务器回 206 却发【从 0 的全量流】（Content-Range 起点不符，
            // 如 123 盘失效签名 URL）。系统性错误——重试必然拿到同样错位响应，且已写入
            // 的数据是错位垃圾。立即返回让 coordinator 走 Path B → run_download_inner
            // 清空临时文件 + 回退单流；绝不当瞬时错误退避重试。
            Err(e @ DownloadError::RangeMisaligned(_)) => return Err(e),
            // 服务器自报真实大小明显大于规划：系统性错误（重试必然拿到同样的
            // Content-Range 分母），需要 coordinator 就地扩容（延长预分配 + 追加
            // 尾段）后重新派工。
            // 立即返回，绝不当瞬时错误退避重试（BUG-HTTP-HINT-UNDERSIZED）。
            Err(e @ DownloadError::TrueSizeLarger(_)) => return Err(e),
            // RangeNotSupported 的两义性处理：
            //   • 没有任何可保留进度：立即返回，让 coordinator 快速回退单流；
            //   • 已有进度（含恢复前历史进度）：按瞬时 200 重试，避免一次响应
            //     波动清掉大文件断点。
            Err(e @ DownloadError::RangeNotSupported(_)) if byte_counts.origin_bytes() == 0 => {
                return Err(e);
            }
            // 插件在凭据刷新阶段以 `onFailure: "fail"` 中止任务：重试不会改变插件的决定，
            // 立即作为任务级失败上抛。
            Err(e) if crate::http_exchange::is_plugin_abort(&e) => return Err(e),
            // 本地磁盘写满：腾出空间前不会自愈，退避重试只会空烧预算。立即作为
            // 致命错误上抛（任务级自动重试的瞬时错误白名单也不含它）。
            Err(e) if is_disk_full(&e) => {
                log_info!(
                    "[segment-retry] task {} seg {} 本地磁盘空间不足，跳过重试直接上报",
                    task_id,
                    seg_idx
                );
                return Err(e);
            }
            // BUG-HTTP-416-RETRY-EXHAUST：416 Range Not Satisfiable 是服务器对
            // 当前 Range 的明确拒绝，重试同一区间必然拿到同样的 416——不能像
            // 瞬时网络错误一样烧完 max_retries 次重试预算才失败。仅当该段自身
            // 从未确认过任何字节（actual_start == seg_start）才立即短路；已有
            // 进度的段保留在下方瞬时错误分支重试，一次孤立的 416 不该扔掉整段
            // 已下的字节。归一为 RangeNotSupported 复用其既有上抛路径
            // （coordinator 捕获后触发单流回退，清空临时文件从头重下）。
            Err(e) if is_range_not_satisfiable(&e) && actual_start == seg_start => {
                log_info!(
                    "[segment-retry] task {} seg {} 收到 416 Range Not Satisfiable 且该段无\
                     历史进度，跳过重试直接上报触发单流回退",
                    task_id,
                    seg_idx
                );
                return Err(DownloadError::RangeNotSupported(RangeRejection::Other(
                    format!("416 ({e})"),
                )));
            }
            Err(e) => {
                if cancel.is_cancelled() {
                    return Err(e);
                }
                // 403/429 是服务器明确拒绝多连接；400 在配额型端点同样意味着
                // "这条连接不会被服务"（见 is_http_400）——重试只会空烧退避，
                // 还会拖慢 coordinator 的开放式首段吸收时机（需要在其余 worker
                // 尽快报告失败后立即扩容其预算）。跳过重试直接上报分类处置。
                let alt_auth_rejected = !sys_lease
                    && matches!(
                        &e,
                        DownloadError::Request(req)
                            if matches!(req.status().map(|s| s.as_u16()), Some(401 | 410))
                    );
                if is_server_rejection(&e) || is_http_400(&e) || alt_auth_rejected {
                    log_info!(
                        "[segment-retry] task {} seg {} 收到服务器拒绝，跳过重试直接上报",
                        task_id,
                        seg_idx
                    );
                    return Err(e);
                }
                // no_range 段（hint 首枪 plain GET）已写入部分字节后中途断流/停滞：
                // 若 Range 裁决为不支持，重连只能带 Range（plain GET 无法从偏移
                // 续传），而带 Range 会作废配额型 token（fnOS 实测）——不重试，
                // 直接上报（fail-loud + 数据保留），把"是否重下"留给用户决策，
                // 绝不替端点烧掉可能仍有效的 token。
                if no_range
                    && actual_start > seg_start
                    && range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_UNSUPPORTED
                {
                    log_info!(
                        "[segment-retry] task {} seg {} plain 流中途断开且服务器不支持 Range，\
                         跳过带 Range 的重连直接上报",
                        task_id,
                        seg_idx
                    );
                    return Err(e);
                }
                // Recover actual_start *and* seg_end from DB for partial progress.
                // seg_end may have been shrunk by a coordinator split since we started.
                let attempt_start = actual_start;
                let segs = db.load_segments(task_id).await?;
                if let Some(seg) = segs.iter().find(|s| s.index == seg_idx) {
                    seg_end = seg.end_byte;
                    actual_start = seg_start + seg.downloaded_bytes;
                    // 写盘失败时共享进度还含没写出去的缓冲：重连若又失败，协调器会按它重派。
                    update_seg_state(seg_states, seg_idx, seg.downloaded_bytes);
                    if actual_start > seg_end {
                        // Segment completed during previous attempt.
                        return Ok(seg.downloaded_bytes);
                    }
                }
                // 从偏移处重连必须带 Range：裁决未到（PROBING）时先等它落地，不在
                // 未验证的端点上发 bounded Range。等待以 HINT_PROBE_DELAY +
                // PROBE_TIMEOUT 为界，取消立即退出。
                while no_range
                    && actual_start > seg_start
                    && range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_PROBING
                {
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                        _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                    }
                }
                // 预算按「连续无实质进展的失败」计：本次尝试落盘超过
                // RETRY_PROGRESS_RESET_BYTES（慢链路上常见的下一段 → 停滞 → 重连）就
                // 重新计数，不让长时间下载因零星断流累计耗尽预算而整段失败；涓流式
                // 「每次只给一块就断」的服务器既重置不了预算，也受总次数封顶约束。
                total_failures += 1;
                if actual_start - attempt_start >= RETRY_PROGRESS_RESET_BYTES {
                    attempts = 0;
                }
                attempts += 1;
                // 预算按本次错误类别选取（见 `segment_retry_budget`）：快放手只对
                // 传输层失败生效，HTTP 类瞬时错误仍按原预算段内重试。
                let max_retries = segment_retry_budget(
                    !sys_lease,
                    fast_release,
                    crate::net_failure::classify_download_error(&e).is_some(),
                );
                if attempts >= max_retries
                    || total_failures >= max_retries.saturating_mul(RETRY_TOTAL_CEILING_FACTOR)
                {
                    return Err(e);
                }
                // 瞬时失败必须留痕：截断/停滞/网络错误此前静默进退避，日志里
                // 只见"最后一击"（如重连撞 400），无法还原首因（断流 vs 停滞）。
                tracing::debug!(
                    "[segment-retry] task {} seg {} 瞬时失败（第 {}/{} 次重试前）：{}",
                    task_id,
                    seg_idx,
                    attempts,
                    max_retries,
                    e
                );
                let delay = RETRY_BASE_DELAY * 2u32.saturating_pow(attempts - 1);
                tokio::select! {
                    _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
                if event_tx
                    .send(WorkerEvent::Retrying {
                        seg_index: seg_idx,
                        attempt: attempts,
                        error: e.to_string(),
                    })
                    .await
                    .is_err()
                {
                    tracing::debug!("HTTP coordinator event receiver closed");
                    return Err(DownloadError::Cancelled);
                }
            }
        }
    }
}

/// hint 首响应为 200 且未宣告 `Accept-Ranges` 时的一次性 Range 探针。
///
/// 不宣告不等于不支持：不少 CDN 对 plain GET 不发 `Accept-Ranges`，收到
/// Range 却照常回 206。只发【一次】`GET Range: bytes=0-0`
/// （与后续分段请求同形：经 `spec.request_for` + `build_request` 带齐捕获的
/// Cookie / 请求头 / UA）。
///
/// 绝不附 `If-Range`：本引擎全程不发该头（见 do_segment 的 plain_first
/// 注释与 `resume_uses_validated_plain_range_without_if_range`）——部分
/// 一次性签名 CDN 把签名外的 `If-Range` 视为违规并立即作废 URL，403 后
/// 再降级已无法恢复。版本一致性改后验比对：探针 206 的 ETag 与
/// `Content-Range` 总大小须与首响应一致（双方都给出时才比，CDN 剥离
/// validator / 首响应无 Content-Length 时不误判），对不上判不支持，
/// 不把另一个版本的 Range 能力学到本任务头上。
///
/// 仅 206、未压缩、`Content-Range` 起点为 0 且上述比对通过判支持；200 / 416 /
/// 其它状态 / 传输错误 / 超时一律判不支持——维持既有单流，探针永不拆掉
/// 已建立的 plain GET 流。取消返回 `None`（不裁决，resume 时重新判定）。
/// 响应体（至多 1 字节）直接丢弃。
async fn probe_hint_range_support(
    client: Client,
    spec: Arc<crate::http_exchange::DownloadSpec>,
    url: String,
    first_etag: Option<String>,
    first_total: Option<i64>,
    cancel: CancellationToken,
) -> Option<bool> {
    let (target, used) = spec.request_for(&url);
    let req = crate::http_exchange::build_request(&client, &target, reqwest::Method::GET, &used)
        .header("Range", "bytes=0-0")
        .timeout(crate::http_exchange::PROBE_TIMEOUT);
    let sent = tokio::select! {
        _ = cancel.cancelled() => return None,
        r = req.send() => r,
    };
    let resp = match sent {
        Ok(resp) => resp,
        Err(_) => return Some(false),
    };
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT
        || crate::http_resume::parse_content_range_start(resp.headers()) != Some(0)
        || crate::http_resume::detect_content_encoding(resp.headers()).is_some()
        || crate::http_resume::unsupported_content_encoding(resp.headers()).is_some()
    {
        return Some(false);
    }
    let probe_etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok());
    if let (Some(first), Some(probe)) = (first_etag.as_deref(), probe_etag)
        && !first.is_empty()
        && !probe.is_empty()
        && first != probe
    {
        return Some(false);
    }
    if let (Some(first), Some(probe)) = (
        first_total,
        crate::http_resume::parse_content_range_total(resp.headers()),
    ) && first != probe
    {
        return Some(false);
    }
    Some(true)
}

/// 把一次性探针放到独立任务里与首段 body 读取并发执行：先等
/// [`HINT_PROBE_DELAY`]，很快就能下完的任务不发探针、直接判不支持。裁决到达时再经
/// CAS（PROBING → SUPPORTED / UNSUPPORTED）+ `RangeVerdict` 事件送达
/// coordinator。首流绝不等探针：探针被服务器晾着不回（PROBE_TIMEOUT
/// 内）时 body 照常读，任务甚至可以先于裁决下完——那时事件发往已收尾
/// 的 coordinator 被忽略即可。调用方须已 CAS 占位 PROBING，保证每任务
/// 至多一个探针；取消时不裁决（状态停在 PROBING，本次运行随取消收尾，
/// resume 以 UNKNOWN 重新判定）。
#[allow(clippy::too_many_arguments)]
fn spawn_hint_range_probe(
    task_id: String,
    client: Client,
    spec: Arc<crate::http_exchange::DownloadSpec>,
    url: String,
    first_etag: Option<String>,
    first_total: Option<i64>,
    cancel: CancellationToken,
    range_verdict: Arc<AtomicU8>,
    event_tx: mpsc::Sender<WorkerEvent>,
    seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>>,
) {
    tokio::spawn(async move {
        let started = Instant::now();
        let before = hint_progress(&seg_states).map_or(0, |(done, _)| done);
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(HINT_PROBE_DELAY) => {}
        }
        if event_tx.is_closed() {
            return;
        }
        let worthwhile = hint_progress(&seg_states).is_some_and(|(done, left)| {
            hint_probe_worthwhile(done - before, left, started.elapsed())
        });
        let supports_range = if worthwhile {
            let Some(supports_range) =
                probe_hint_range_support(client, spec, url, first_etag, first_total, cancel).await
            else {
                return;
            };
            log_info!(
                "[coordinator] task {} hint 首响应 200 未宣告 Accept-Ranges，bytes=0-0 探针裁决 supports_range={}",
                task_id,
                supports_range
            );
            supports_range
        } else {
            false
        };
        let verdict = if supports_range {
            RANGE_VERDICT_SUPPORTED
        } else {
            RANGE_VERDICT_UNSUPPORTED
        };
        if range_verdict
            .compare_exchange(
                RANGE_VERDICT_PROBING,
                verdict,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
            && event_tx
                .send(WorkerEvent::RangeVerdict { supports_range })
                .await
                .is_err()
        {
            tracing::debug!("HTTP coordinator event receiver closed");
        }
    });
}

/// Download a single segment.  Returns `downloaded_bytes` for the segment.
///
/// The worker detects dynamic segment shrinking (from coordinator splits) by
/// reading the shared `seg_states` **before** each write.  Writes are truncated
/// at the effective boundary to prevent cross-segment data corruption.
#[allow(clippy::too_many_arguments)]
pub(super) async fn do_segment(
    task_id: &str,
    seg_idx: i32,
    url: &str,
    dest: &Path,
    seg_start: i64,
    actual_start: i64,
    seg_end: i64,
    open_ended: bool,
    // hint 模式（Range 未经验证）的首连接：不带 Range/If-Range 的 plain GET，
    // 仅在 actual_start == 0 时生效（重试推进起点后自然回到带 Range 路径）。
    no_range: bool,
    // 当前租约是否 SYS 槽位。钉定节点 / 备选路径上的非 206 与压缩响应是该节点
    // 自身的问题，不得学习成任务级 conn_sensitive 或 24h 域名单连接缓存。
    sys_lease: bool,
    client: &Client,
    sys_peer: Option<&StdMutex<Option<crate::cdn::node_pool::SysPeer>>>,
    cancel: &CancellationToken,
    conn_sensitive: &AtomicBool,
    reconnect_hostile: &AtomicBool,
    // open-ended 首响应 Established 事件 latch（由 with_retry 持有，重试不重发）。
    open_ended_established_sent: &mut bool,
    // Range 能力裁决（RANGE_VERDICT_*）：仍为 UNKNOWN 时由本函数依据首响应
    // 裁决（206 或 `Accept-Ranges: bytes` → SUPPORTED，否则 UNSUPPORTED），
    // 并经 `event_tx` 通知 coordinator（吸收/放行 ramp）。
    range_verdict: &Arc<AtomicU8>,
    event_tx: &mpsc::Sender<WorkerEvent>,
    byte_counts: &SegmentByteCounts,
    generation_evidence: &GenerationEvidence,
    // 跨 worker 共享的重定向终点与请求建立延迟观测（见 request_path 模块）。
    request_path: &RequestPath,
    // 当前规划总大小的共享视图（coordinator 就地扩容时更新，见 planned_total 注释）。
    planned_total: &AtomicI64,
    // `planned_total` 是否为【未经 probe 验证的估计值】（fresh hint 模式）。true 时
    // Content-Range 分母才是权威真实大小，扩容检查采零容差；见下方 size-check 注释。
    size_is_estimate: bool,
    // hint 模式跨段版本一致性基线（首个 206 的 validator latch），见
    // check_cross_segment_validators。
    first_validators: &StdMutex<Option<(String, String)>>,
    db: &Db,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    speed_limiter: &SpeedLimiter,
    spec: &Arc<crate::http_exchange::DownloadSpec>,
    expected_etag: &str,
    expected_last_modified: &str,
    sync_gate: &FileSyncGate,
    durable_progress: &StdMutex<HashMap<i32, i64>>,
    scope: ReportScope,
    spawn_gen: i64,
) -> Result<i64, DownloadError> {
    if actual_start > seg_end {
        // Already complete.
        return Ok(seg_end - seg_start + 1);
    }

    // 插件 `maxRangeBytes`：本次请求的 Range 跨度 ≤ cap。段内剩余区间由
    // `do_segment_with_retry` 逐窗口衔接；无 cap 时 `request_end == seg_end`，行为不变。
    let window_cap = spec.current().range_window_cap();
    let windowed = window_cap.is_some();
    let request_end = match window_cap {
        Some(cap) => seg_end.min(actual_start.saturating_add(cap - 1)),
        None => seg_end,
    };
    // 本请求允许写入的末字节：窗口模式下不得越过窗口末尾（含开放式首段的预算延伸）。
    let write_limit = move |effective_end: i64| {
        if windowed {
            effective_end.min(request_end)
        } else {
            effective_end
        }
    };
    // hint 模式首连接完全不带 Range；其余分段与 aria2 一致，只发送 Range。
    // 部分一次性签名端点会把 If-Range 视为签名外请求头并立即作废 URL，
    // 收到 403 后再重试纯 Range 已无法恢复。版本一致性由 206 响应的
    // ETag/Last-Modified 后验校验保证。有 cap 的源拒绝无 Range / 开放式 Range，
    // 首连接也必须带有界 Range。
    let plain_first = no_range && actual_start == 0 && !windowed && !spec.verifies_replacement();
    // 多段下载始终用 GET——上游 resolve_file_info 已确保 spec.is_get_like()。
    let range = if open_ended && !windowed {
        format!("bytes={actual_start}-")
    } else {
        format!("bytes={}-{}", actual_start, request_end)
    };
    // 等响应头与 cancel、头超时竞速：惩罚型/停滞服务器可能接受 TCP 连接后长时间
    // 不回响应头（client 只有 connect_timeout，响应头无超时），不竞速则删除/取消
    // 被卡住、尾段一条沉默连接拖住整个任务。超时只覆盖等头阶段，不限制 body 速度。
    let header_timeout = if reconnect_hostile.load(Ordering::Relaxed) {
        RESPONSE_HEADER_TIMEOUT_HOSTILE
    } else {
        RESPONSE_HEADER_TIMEOUT
    };
    // 重定向终点复用：只用于 SYS 租约的 Range 请求。钉定节点 / 备选路径按自身路由
    // 解析原始主机；hint 首连接 plain GET 是配额型端点的生命线，均保持原始 URL。
    let reuse_redirect = sys_lease && !plain_first;
    let mut direct = if reuse_redirect {
        request_path.redirect_target()
    } else {
        None
    };
    // hint 模式跳过了探测，反机器人质询 / 浏览器 UA 被拒只能在真实请求上首次暴露：换中性
    // UA 重发同一请求。`escape_bot_challenge` 对已是中性 UA 的请求不再重发；另设硬上限，
    // 防止身份被并发改写后对同一请求反复重发、分段永久卡住。
    // A 206 that provably does not serve the planned file at the requested offset.
    let foreign_partial = |resp: &reqwest::Response| {
        let headers = resp.headers();
        let etag = headers
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
            && (crate::http_resume::parse_content_range_start(headers) != Some(actual_start)
                || crate::http_resume::parse_content_range_total(headers)
                    != Some(planned_total.load(Ordering::Relaxed))
                || (!expected_etag.is_empty() && !etag.is_empty() && etag != expected_etag))
    };
    const MAX_UA_RESENDS: u8 = 2;
    let mut refreshed = false;
    let mut ua_resends: u8 = 0;
    let (resp, used) = loop {
        // A cached target is only a shortcut; credentials and track-specific delivery headers
        // still belong to the (possibly refreshed) source URL.
        let (origin_target, used) = spec.request_for(url);
        // 单 GET 探测保留的首响应（一次性 URL 的唯一一次请求）：首连接直接消费它，不再发请求。
        // 只有零进度的 plain 首连接会取；重试 / 其余分段照常发 Range 请求。
        if plain_first && let Some(held) = spec.take_held_response() {
            // 探测没有留下跳转链；没有跳转时它就是全部，否则只作补充。
            let landing = held.url().clone();
            let whole = reqwest::Url::parse(url).is_ok_and(|start| start == landing);
            request_path.record_route(&[(landing, held.remote_addr())], whole);
            break (held, used);
        }
        let mut req = if let Some(target) = direct.as_deref() {
            crate::http_exchange::build_request(client, target, reqwest::Method::GET, &used)
                .cached_redirect_from(&*origin_target)
        } else {
            crate::http_exchange::build_request(client, &origin_target, reqwest::Method::GET, &used)
        };
        if !plain_first {
            req = req.header("Range", &range);
        }
        let sent_at = Instant::now();
        let mut trace = RequestTrace::default();
        let sent = tokio::select! {
            _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
            r = tokio::time::timeout(header_timeout, req.send_tracked(&mut trace)) => r,
        };
        // 直连终点失败（传输错误、头超时、非 206 或错误页的 206）：终点可能已过期、一次性或按
        // 请求分配（过期终点常回 200 全量 / HTML 错误页）。本任务内放弃复用并立即改发
        // 原始 URL——不消耗段重试预算，也不把终点的 403 / 200 误当成服务器拒绝多连接
        // 或 Range 失效。
        if direct.is_some() {
            let failure = match &sent {
                Ok(Ok(r)) if r.status() == reqwest::StatusCode::PARTIAL_CONTENT => {
                    (foreign_partial(r)
                        && spec
                            .check_html_response(r, url, &reqwest::Method::GET)
                            .is_err())
                    .then(|| "206 HTML error page".to_owned())
                }
                Ok(Ok(r)) => Some(r.status().to_string()),
                Ok(Err(e)) => Some(e.to_string()),
                Err(_) => Some(format!(
                    "no response headers within {}s",
                    header_timeout.as_secs()
                )),
            };
            if let Some(failure) = failure {
                log_info!(
                    "[coordinator] task {} seg {} 重定向终点直连失败（{}），本任务改回原始 URL",
                    task_id,
                    seg_idx,
                    failure
                );
                request_path.abandon_redirect();
                direct = None;
                continue;
            }
        }
        let resp = match sent {
            Ok(r) => r?,
            Err(_) => {
                return Err(DownloadError::Other(format!(
                    "segment {seg_idx} stalled: no response headers received within {}s",
                    header_timeout.as_secs()
                )));
            }
        };
        request_path.record_setup(sent_at.elapsed());
        request_path.record_route(&trace.hops, direct.is_none() && resp.status().is_success());
        match spec
            .escape_bot_challenge(&used, &resp, &trace, db, task_id)
            .await
        {
            Some(_) if ua_resends >= MAX_UA_RESENDS => break (resp, used),
            Some(_) => ua_resends += 1,
            None if refreshed => break (resp, used),
            // 被拒（401 / 403 / 410）且有插件声明 refresh：换发凭据后重发同一请求，
            // 每个请求至多一次，不消耗段重试预算。
            None => match spec.refresh_rejected(&used, resp).await? {
                Rejection::Resend => refreshed = true,
                Rejection::Unhandled(resp) => break (resp, used),
                Rejection::Refused(error) => return Err(error.into()),
            },
        }
    };
    let total = planned_total.load(Ordering::Relaxed);
    let upper_bound = if open_ended && !windowed {
        total - 1
    } else {
        request_end
    };
    spec.confirm_replacement_range(
        &resp,
        (!plain_first).then_some((actual_start, upper_bound)),
        total,
    )?;
    let resp = resp.error_for_status()?;
    // A 200 HTML response cannot be written or reused for a binary task.
    // For a Range request, a 200 falls back to a plain GET. A 206 mislabelled as
    // HTML is kept only when it provably serves the planned file: an expired link
    // may answer with a range of its error page, which must neither be written nor
    // discard the checkpoint as a version change.
    let html_check = spec.check_html_response(&resp, url, &reqwest::Method::GET);
    let safe_for_reuse = html_check.is_ok();
    let accepted_open_ended_200 = safe_for_reuse
        && open_ended
        && actual_start == 0
        && resp.status() == reqwest::StatusCode::OK
        && request_end >= seg_end;
    if plain_first || spec.html_only || foreign_partial(&resp) {
        html_check?;
    }
    spec.confirm(&used);
    // 记录 SYS 租约实际连接的 HTTPS 对端（域名取跟随重定向后的最终 URL）。
    if crate::cdn::sys_peer_allowed(sys_lease, resp.url().scheme() == "https")
        && let Some(cell) = sys_peer
        && let (Some(host), Some(addr)) = (resp.url().domain(), resp.remote_addr())
        && let Ok(mut slot) = cell.lock()
    {
        *slot = Some(crate::cdn::node_pool::SysPeer {
            host: host.to_owned(),
            ip: addr.ip(),
        });
    }
    spec.persist_confirmed_ua(&used, db, task_id).await;
    if reuse_redirect && direct.is_none() && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
        request_path.learn_redirect(url, resp.url().as_str());
    }

    // --- Range 能力裁决（hint 模式，每任务恰好一次）------------------------
    // 依据首个成功响应：206（服务器履行了 Range）或携带
    // `Accept-Ranges: bytes`（plain GET 下服务器自述支持）→ SUPPORTED，
    // 不发探针；`Accept-Ranges: none` 是明确拒绝 → UNSUPPORTED，同样
    // 不发探针。200 且未宣告只说明服务器没自述、不说明不支持（部分 CDN
    // 不宣告但照常回 206）——CAS 占位 PROBING 后把
    // 至多一次 `Range: bytes=0-0` 探针放到独立任务与 body 读取并发，
    // 裁决到达时再送事件；首流绝不等探针（探针被晾着不回时 body 照常
    // 读，PROBING 期间 ramp 门控不放行任何带 Range 的分段）。即时裁决
    // 的事件在进入写循环【之前】送出——UNSUPPORTED 时 coordinator 要赶
    // 在本段预算耗尽前完成吸收合并；探针裁决迟到于段完成时由
    // coordinator 的 Done 门控 / RangeVerdict 处理兜底。
    if range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_UNKNOWN {
        let accept_ranges: Vec<String> = resp
            .headers()
            .get_all(reqwest::header::ACCEPT_RANGES)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .map(|t| t.trim().to_ascii_lowercase())
            .collect();
        let advertised = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
            || accept_ranges.iter().any(|t| t == "bytes");
        let refused = accept_ranges.iter().any(|t| t == "none");
        if !advertised && !refused && resp.status() == reqwest::StatusCode::OK {
            if range_verdict
                .compare_exchange(
                    RANGE_VERDICT_UNKNOWN,
                    RANGE_VERDICT_PROBING,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                // 裁决落地前这条流就是唯一生命线：放宽停滞容忍、不拆分。
                reconnect_hostile.store(true, Ordering::Relaxed);
                let first_etag = resp
                    .headers()
                    .get(reqwest::header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let first_total = resp
                    .headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<i64>().ok())
                    .filter(|v| *v > 0);
                spawn_hint_range_probe(
                    task_id.to_owned(),
                    client.clone(),
                    Arc::clone(spec),
                    url.to_owned(),
                    first_etag,
                    first_total,
                    cancel.clone(),
                    Arc::clone(range_verdict),
                    event_tx.clone(),
                    Arc::clone(seg_states),
                );
            }
        } else {
            let supports_range = advertised;
            let verdict = if supports_range {
                RANGE_VERDICT_SUPPORTED
            } else {
                RANGE_VERDICT_UNSUPPORTED
            };
            if range_verdict
                .compare_exchange(
                    RANGE_VERDICT_UNKNOWN,
                    verdict,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
                && event_tx
                    .send(WorkerEvent::RangeVerdict { supports_range })
                    .await
                    .is_err()
            {
                tracing::debug!("HTTP coordinator event receiver closed");
                return Err(DownloadError::Cancelled);
            }
        }
    }

    // --- Range support verification ----------------------------------------
    // We sent a `Range: bytes=X-Y` header; the server MUST respond with 206
    // Partial Content if it honours Range requests.  A 200 OK response means
    // the server ignored the Range header and is streaming the full file from
    // byte 0 — writing that body at `actual_start` would overwrite adjacent
    // segments and silently corrupt the assembled output file.
    //
    // Observed with FnOS NAS "multiple-download?token=..." endpoints: the
    // server accepts the Range header syntactically but always replies 200 +
    // full content, making multi-segment assembly impossible.
    //
    // Fix: record the host so future tasks automatically use single-stream
    // mode (24 h TTL via the existing single-conn cache); return an error so
    // the coordinator cancels all workers for the current attempt.  On retry
    // the cached policy kicks in and the download proceeds in single-stream.
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        // Range 返回 non-206 时先依据响应 validator 区分文件版本变化与真正不支持
        // Range；不能把一次文件替换误记成整个域名 24h 单连接。
        let resp_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let resp_lm = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        // HTML 错误页的 validator 属于那个页面，不说明文件换了版本。
        let version_changed = safe_for_reuse
            && !plain_first
            && ((!expected_etag.is_empty() && !resp_etag.is_empty() && resp_etag != expected_etag)
                || (!expected_last_modified.is_empty()
                    && !resp_lm.is_empty()
                    && resp_lm != expected_last_modified));
        // validator 变化：清空旧数据重下新版本；不污染域名连接能力缓存。
        if version_changed {
            return Err(DownloadError::VersionChanged(resp.status().to_string()));
        }

        // 开放式首段 + 从 0 起：200 全量流与我们请求的字节完全一致（服务器
        // 忽略/不支持 Range 时对 `bytes=0-` 返回整文件），直接采用——写循环按
        // 共享预算截断，行为与 206 无异。不置 conn_sensitive、不记录单连接
        // 缓存（这条流本身就是最优路径；其余 worker 的非 206 照常走信号路径）。
        if !accepted_open_ended_200 {
            // 连接敏感信号：服务器对 Range 请求返回了非 206（且非版本变化）——典型于 alist
            // 代理云盘在连接压力下偶发全量响应。置位后 coordinator 衰减【主动拆分】以降低连接
            // churn，减少后续瞬时 200 的发生（保留 reactive 拆分做尾段抢救）。一次性 latch，
            // 仅首次置位打日志。
            if sys_lease && !conn_sensitive.swap(true, Ordering::Relaxed) {
                log_info!(
                    "[coordinator] task {} 检测到连接敏感（服务器对 Range 请求返回 {}），\
                 停止主动拆分以降低连接 churn",
                    task_id,
                    resp.status()
                );
            }
            // 历史或本轮任一成功 Range 都证明该主机具备 Range 能力；偶发 200
            // 不能把整个域名标记成单连接。HTML 错误页同样说明不了 Range 能力。
            if sys_lease && safe_for_reuse && byte_counts.origin_bytes() == 0 {
                record_single_conn_domain_persist(url, db);
            }
            return Err(DownloadError::RangeNotSupported(RangeRejection::Http(
                resp.status(),
            )));
        }
        log_info!(
            "[coordinator] task {} seg {} 开放式首段收到 200 全量流（{}），\
             从 0 起字节等价，直接采用",
            task_id,
            seg_idx,
            if plain_first {
                "hint 首连接 plain GET"
            } else {
                "服务器忽略 Range"
            }
        );
    }

    // --- Content-Range 起点对齐校验（BUG-CDN-206-BYTE0-FULLSTREAM）----------
    // 收到 206 不代表服务器真的返回了我们请求的区间。劣质 CDN（如 123 盘免费下载
    // 节点）在签名 URL 失效/超配额时，对 `Range: bytes=X-Y` 回 206 却发【从 byte 0
    // 的全量流】（Content-Range 起点为 0，或整体缺失）。若不校验，seek(actual_start)
    // 后写入的是文件开头字节 → 字节数写满区间（骗过末尾仅校验字节数量的完整性
    // 检查），但内容整体错位 → 完整大小的损坏文件（无 checksum 时无法察觉）。
    // 这里断言 Content-Range 起点 == 本段请求起点，不符则返回 RangeMisaligned，由
    // coordinator 走 Path B 回退单流（单流全量请求不带 Range，服务器"忽略 Range 返
    // 全量"的行为反而正常，能下到正确文件）。不置 conn_sensitive——这不是连接压力
    // 而是链接失效，且随后 Path B 会取消所有 worker。
    let cr_start = crate::http_resume::parse_content_range_start(resp.headers());
    if crate::http_exchange::is_range_response_misaligned(cr_start, actual_start) {
        log_info!(
            "[coordinator] task {} seg {} Content-Range 错位：请求起点 {} 但响应起点 {:?}\
             （服务器在 206 上返回错位/从-0 的全量流），回退单流",
            task_id,
            seg_idx,
            actual_start,
            cr_start
        );
        return Err(DownloadError::RangeMisaligned(format!(
            "segment {}: requested Range start {} but response Content-Range start is {:?}",
            seg_idx, actual_start, cr_start
        )));
    }

    // --- ETag / Last-Modified consistency check -----------------------------
    // Verify that this segment's response comes from the same file version as
    // the initial probe.  A mismatch means the server updated the file while
    // we're downloading — the resulting file would be a corrupt splice of two
    // different versions. An ETag mismatch is always fatal (strong validator);
    // a Last-Modified-only mismatch is tolerated when the response's
    // `Content-Range` total and start agree with the known total/offset —
    // that pattern is CDN edge clock/format drift on identical content, not
    // an actual file change (see [`crate::http_exchange::validator_mismatch_is_fatal`]).
    //
    // 版本一致性守卫【先于】下方的“真实大小 > 规划”扩容检查执行：文件在下载中途被
    // 替换应被判定为【版本变化】（fail-fast），而不是先触发一次整体扩容重下、再在
    // 陈旧 validator 上失败。（fresh hint 模式下 expected_etag 为空 → 守卫被跳过，此
    // 次序调整只影响 probe 验证过的下载。）
    //
    // Only check when the probe returned a non-empty value AND the segment
    // response also provides the header.  Many CDN edge servers strip these
    // headers on Range responses, so a missing header is not an error.
    let resp_etag_str = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let resp_lm_str = resp
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    generation_evidence.note_response_validators(resp_etag_str, resp_lm_str);
    let etag_mismatch =
        !expected_etag.is_empty() && !resp_etag_str.is_empty() && resp_etag_str != expected_etag;
    let last_modified_mismatch = !expected_last_modified.is_empty()
        && !resp_lm_str.is_empty()
        && resp_lm_str != expected_last_modified;
    if etag_mismatch || last_modified_mismatch {
        let content_range_total = crate::http_resume::parse_content_range_total(resp.headers());
        let known_total = planned_total.load(Ordering::Relaxed);
        if crate::http_exchange::validator_mismatch_is_fatal(
            etag_mismatch,
            last_modified_mismatch,
            content_range_total,
            known_total,
            cr_start,
            Some(actual_start),
        ) {
            // VersionChanged 而非 Other：与非 206 路径一致，do_segment_with_retry
            // 立即短路（不退避重试），并走 Path B 清盘重下新版本。
            return Err(DownloadError::VersionChanged(format!(
                "segment {seg_idx}: validator mismatch — probe etag=\"{expected_etag}\" \
                 lm=\"{expected_last_modified}\", segment etag=\"{resp_etag_str}\" \
                 lm=\"{resp_lm_str}\". The file may have changed on the server during download."
            )));
        }
        generation_evidence.note_lm_drift_tolerated();
        tracing::debug!(
            "[coordinator] task {} seg {} Last-Modified 跨 CDN edge 不同（probe=\"{}\" 本段=\"{}\"）\
             但 Content-Range 总大小（{:?}，已知 {}）与请求起点（{:?}，请求 {}）均一致，\
             判定为时钟/格式差异，继续该段下载",
            task_id,
            seg_idx,
            expected_last_modified,
            resp_lm_str,
            content_range_total,
            known_total,
            cr_start,
            actual_start
        );
    }

    // --- hint 模式（无 probe 基线）的跨段版本一致性 latch --------------------
    // probe 被跳过时 expected_etag/expected_last_modified 均为空，上方两个守卫恒
    // 不生效——多段之间没有任何版本一致性保障：文件在下载中途被【替换】会拼出
    // 新旧混合的静默损坏文件（含就地扩容追加的尾段与前缀不同版本的情形）。这里
    // 以第一个 206 响应携带的 validator 为基线，之后所有段与之比较；漂移 →
    // VersionChanged（Path B 清空回退单流，重下新版本）。比较策略与 probe 路径
    // 一致：双方非空才比较，CDN 剥离 validator 时永不误报。
    if expected_etag.is_empty() && expected_last_modified.is_empty() {
        let resp_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let resp_lm = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if let Err((base_etag, base_lm)) =
            check_cross_segment_validators(first_validators, resp_etag, resp_lm)
        {
            // 与 probe 路径同一判据：仅 Last-Modified 不同、而 Content-Range 总大小
            // 与起点均一致时是多 edge CDN 的时钟/格式差异，不是版本变化；ETag 双方
            // 非空且不同仍致命。
            let etag_mismatch =
                !base_etag.is_empty() && !resp_etag.is_empty() && base_etag != resp_etag;
            let lm_mismatch = !base_lm.is_empty() && !resp_lm.is_empty() && base_lm != resp_lm;
            let fatal = crate::http_exchange::validator_mismatch_is_fatal(
                etag_mismatch,
                lm_mismatch,
                crate::http_resume::parse_content_range_total(resp.headers()),
                planned_total.load(Ordering::Relaxed),
                cr_start,
                Some(actual_start),
            );
            if !fatal {
                generation_evidence.note_lm_drift_tolerated();
                log_warn!(
                    "[coordinator] task {} seg {} 跨段 Last-Modified 不同（基线=\"{}\" 本段=\"{}\"）\
                     但 Content-Range 总大小与起点一致，判定为 CDN edge 时钟/格式差异，继续",
                    task_id,
                    seg_idx,
                    base_lm,
                    resp_lm
                );
            } else {
                log_info!(
                    "[coordinator] task {} seg {} 跨段 validator 漂移（基线 etag=\"{}\" lm=\"{}\"，\
                     本段 etag=\"{}\" lm=\"{}\"）——文件在下载中被替换，回退重下",
                    task_id,
                    seg_idx,
                    base_etag,
                    base_lm,
                    resp_etag,
                    resp_lm
                );
                return Err(DownloadError::VersionChanged(format!(
                    "segment {seg_idx}: validators drifted across segment responses \
                     (baseline etag=\"{base_etag}\" lm=\"{base_lm}\", \
                     got etag=\"{resp_etag}\" lm=\"{resp_lm}\")"
                )));
            }
        }

        // hint 模式无 probe 基线：`tasks.orig_etag`/`orig_last_modified` 仍是空串。
        // use_server_time 完成时靠 apply_server_mtime 读它落地文件 mtime,但多段路径
        // 没有单流那样"直接锁存实际响应"的出口(见 run_download_inner 的
        // single_result.latched_last_modified)——浏览器扩展 takeover 的大文件走多段,
        // 永远拿不到服务器时间(use_server_time 静默失效,BUG-HINT-MULTISEG-NO-MTIME)。
        // 这里把已通过跨段一致性校验的 validator 落库,供 run_download_inner 完成后
        // 回读;每段都会重复写入同一份值,幂等无害。
        if (!resp_etag.is_empty() || !resp_lm.is_empty())
            && let Err(e) = db.set_task_validator(task_id, resp_etag, resp_lm).await
        {
            log_info!(
                "[coordinator] task {} 持久化 hint 模式 validator 失败:{}(use_server_time 可能回退本地时间)",
                task_id,
                e
            );
        }
        // hint 模式没有 probe：文件起点的那条连接是唯一看到 Content-Disposition /
        // Content-Type 的实际 GET 响应，记为命名证据供完成期精修推断名（先写者胜）。
        if actual_start == 0 {
            crate::http_exchange::record_response_naming(db, task_id, &resp).await;
        }
    }

    // --- 服务器自报真实总大小 > 规划总大小 → 规划偏小，继续会静默截断 -------------
    // 合法 206 的 `Content-Range: bytes X-Y/<total>` 分母是服务器【自报的真实总大小】。
    // 当它大于当前规划的 planned_total 时，规划区间 [0, planned) 只覆盖了文件前缀——
    // 典型：浏览器扩展在 <video> Range 流式播放【渐进上传中】的视频时抓到【当时的部分
    // 大小】并作为 hint 传入，hint 模式跳过 probe 把偏小 hint 当权威总大小
    // （BUG-HTTP-HINT-UNDERSIZED）。返回 TrueSizeLarger 让 coordinator【就地扩容】
    // （延长预分配 + 追加尾段，已下数据零丢弃）后重新派工，下满整文件。
    //
    // planned 必须从共享 planned_total【实时读取】：扩容后 coordinator 已更新该值，
    // 若用 worker 启动时的栈上拷贝，尾段会对同一分母反复误报、永不收敛。
    //
    // 漂移容差取决于 planned 的【来源可信度】（size_is_estimate）：
    //   • size_is_estimate=true（fresh hint 模式）：planned 只是扩展抓到的、未经
    //     probe 验证的猜测值，而 Content-Range 分母才是服务器自报的【权威真实大小】。
    //     故【零容差】——只要 true_total > planned（精确）即触发扩容。任何非零容差
    //     都会重新打开静默截断窗口（例：hint 2_985_000 vs 真实 3_000_000，缺口 15_000
    //     < 1% 容差 29_850 → 尾部 15 KB 被静默丢弃）。
    //   • size_is_estimate=false（resume/probe 路径）：planned 已被 probe/DB 校准，
    //     与磁盘上的分段边界一致。沿用 resume 端一致的 CDN 漂移容差（1%，上限 1MB），
    //     仅在真实大小【明显】更大时才触发，避免与 resume 的“trust DB segments”小漂移
    //     决策相互打架；正常多段（规划值==真实大小，分母相等）永不触发，不影响吞吐。
    // 开放式首段的 200 全量流没有 Content-Range，但其 Content-Length 就是服务器
    // 自报的真实总大小，同样参与"规划偏小"检查（hint 偏小时照常触发就地扩容）。
    let reported_total =
        crate::http_resume::parse_content_range_total(resp.headers()).or_else(|| {
            if resp.status() == reqwest::StatusCode::OK {
                resp.headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<i64>().ok())
                    .filter(|v| *v > 0)
            } else {
                None
            }
        });
    if let Some(true_total) = reported_total {
        let planned = planned_total.load(Ordering::Relaxed);
        let drift_tolerance = if size_is_estimate || scope.strict_total {
            0
        } else {
            (planned / 100).clamp(1, 1_048_576)
        };
        if true_total > planned + drift_tolerance {
            log_info!(
                "[coordinator] task {} seg {} 服务器自报真实大小 {} > 规划总大小 {}（漂移容差 \
                 {}，size_is_estimate={}），hint 偏小/文件增长——就地扩容下满整文件",
                task_id,
                seg_idx,
                true_total,
                planned,
                drift_tolerance,
                size_is_estimate
            );
            return Err(DownloadError::TrueSizeLarger(true_total));
        }
    }

    // Safety net: if a Range response carries Content-Encoding, the raw
    // compressed bytes cannot be spliced into the correct file offset — each
    // segment would need independent decompression but the decompressed size
    // is unpredictable, making precise byte-range assembly impossible.
    //
    // The probe phase now checks GET Range:0-0 specifically and disables
    // multi-segment when Range responses are compressed.  Reaching this point
    // with compression means the server changed behaviour between probe and
    // download (e.g. CDN edge node rotation).  This is extremely rare but we
    // must guard against it to prevent silent file corruption.
    if let Some(enc) = crate::http_resume::detect_content_encoding(resp.headers()) {
        // Record the domain so that the retry (or any future task for this
        // host) automatically uses single-stream mode.
        if sys_lease {
            record_single_conn_domain_persist(url, db);
        }
        return Err(DownloadError::Other(format!(
            "segment {}: server returned Content-Encoding ({:?}) on a Range response. \
             Compressed byte ranges cannot be assembled into a valid file. \
             Please retry — the download will use single-stream mode.",
            seg_idx, enc
        )));
    }
    // 未知但存在的 Content-Encoding（如 compress）：detect 返回 None 会被当 identity
    // 原样拼接 → 损坏。同样回退单流（BUG-HTTP-UNKNOWN-ENCODING-RAW 的多段对应面）。
    if let Some(unknown) = crate::http_resume::unsupported_content_encoding(resp.headers()) {
        if sys_lease {
            record_single_conn_domain_persist(url, db);
        }
        return Err(DownloadError::Other(format!(
            "segment {seg_idx}: server returned unsupported Content-Encoding '{unknown}' on a \
             Range response; cannot assemble byte ranges. Please retry in single-stream mode."
        )));
    }

    if scope.owns_task_total {
        spec.record_data_response(db, task_id, &resp, true, false)
            .await?;
    }

    // 注：旧版本会在 segment 0 响应中提取 Content-Disposition 的"更好文件名"
    // 写入 DB 并通知客户端 UI，run_download_inner 末尾再据此 dedup + 重定向
    // dest_path。该机制已移除——新架构下文件名由 DownloadManager 在
    // do_start_task 同步段统一决策（probe 阶段读取 Content-Disposition），
    // 所有下载器内部不再变更文件名，避免与 manager 的 reserved_temp_paths
    // 协调断裂导致并发冲突（参见 PR #296 自我冲突回归 bug）。

    // open-ended 首响应已通过全部校验、即将读 body：通知 coordinator 立即
    // 放队（不必等下一个 ramp tick）。latch 保证重试路径不重发。
    // hint 模式即时裁决已在上方先发；探针裁决并发到达，PROBING 期间
    // ramp 门控保证不会提前放出带 Range 的分段。
    if open_ended && !*open_ended_established_sent {
        *open_ended_established_sent = true;
        if event_tx
            .send(WorkerEvent::OpenEndedEstablished)
            .await
            .is_err()
        {
            tracing::debug!("HTTP coordinator event receiver closed");
            return Err(DownloadError::Cancelled);
        }
    }

    // 到这里响应已通过状态、Range、validator、大小与编码校验；在 body 流存活
    // 期间登记为“当前 generation 正在被服务”。403/429 只有与这份同时成功证据
    // 并存，才有资格学习域名连接上限。
    let _active_response = generation_evidence.response_started(seg_idx);

    let mut stream = crate::http_exchange::response_stream(resp).inspect(|chunk| {
        if let (Some(counts), Ok(bytes)) = (&byte_counts.replacement, chunk) {
            counts
                .received
                .fetch_add(bytes.len() as i64, Ordering::Relaxed);
        }
    });

    let file = OpenOptions::new().write(true).open(dest).await?;
    let seg_remaining = request_end - actual_start + 1;
    let buf_cap = buf_writer_capacity_for_segment(seg_remaining);
    let mut file = tokio::io::BufWriter::with_capacity(buf_cap, file);
    file.seek(std::io::SeekFrom::Start(actual_start as u64))
        .await?;
    // 后台 fdatasync 用的同文件独立句柄，首个落库周期才创建（短段不付这个 fd）。
    let mut sync_handle: Option<Arc<std::fs::File>> = None;

    let mut seg_downloaded = actual_start - seg_start;
    let mut last_db_save = Instant::now();
    // durable_offset：仅记录【已被 fdatasync 覆盖】的偏移，供周期落库使用，以维持
    // BUG-COORD-FSYNC 不变式（"DB 偏移 <= 已持久化字节"）。异常退出/段完成路径不
    // 经此水位，直接 fsync + 落 seg_downloaded（见循环内各 break 分支及循环后收尾）。
    // pending_snap 暂存"已写入页缓存但尚未被 fsync 覆盖"的最新快照，待后续 fsync
    // 覆盖后提交，使各段落库水位仅滞后约一个落库周期。
    let mut durable_offset = seg_downloaded;
    let mut pending_snap: Option<(i64, Instant)> = None;

    // The effective end byte, which may shrink if the coordinator splits us.
    //
    // This is a *read-only mirror* of `seg_states[seg_idx].end_byte`.  The
    // coordinator owns the canonical value (see ownership contract on
    // `update_seg_state`); we re-read it before each write to honour any
    // split that happened since our last chunk.
    let mut effective_end = seg_end;

    // 标记我们是否真正抵达了段边界（写满了 [actual_start, effective_end]）。
    // 只有在 `write_len == 0`（预算耗尽）或 `write_len < bytes.len()`（截断本块
    // 命中边界）这两条 break 路径上才置为 true。若循环因 `None`（流被服务器
    // 干净地提前关闭，常见于大文件尾部的 CDN 故障）退出而此标志仍为 false，
    // 说明收到的字节少于请求的区间——必须返回 Err 触发 do_segment_with_retry
    // 的指数退避重试，而非把截断段当作成功（否则会留下内容空洞，仅被末尾的
    // 聚合检查 seg_total < effective_total_bytes 捕获，迫使整任务重启而非廉价
    // 的单段重试）。
    let mut boundary_reached = false;
    let mut verified_remaining = spec
        .verifies_replacement()
        .then(|| upper_bound - actual_start + 1);

    let mut provisional =
        byte_counts
            .replacement
            .as_ref()
            .map(|counts| ProvisionalSegmentProgress {
                counts,
                seg_states,
                seg_idx,
                initial: seg_downloaded,
                written: 0,
            });
    let body_result = 'body: loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                if provisional.is_some() {
                    break 'body Err(DownloadError::Cancelled);
                }
                file.flush().await?;
                // Resume trusts this offset: a failed sync must not advance its checkpoint.
                sync_gate.sync_now(file.get_ref()).await?;
                update_seg_state(seg_states, seg_idx, seg_downloaded);
                db
                    .update_segment_progress_bounded(
                        task_id, seg_idx, seg_downloaded, seg_start, spawn_gen,
                    )
                    .await?;
                return Err(DownloadError::Cancelled);
            }
            result = tokio::time::timeout(
                // 停滞容忍双档：普通流 5s（重连廉价，快速回收死连接）；吸收
                // 合并后的唯一生命线 60s（重连必被拒，对齐 aria2 --timeout）。
                if reconnect_hostile.load(Ordering::Relaxed) {
                    CHUNK_STALL_TIMEOUT_HOSTILE
                } else {
                    CHUNK_STALL_TIMEOUT
                },
                stream.next(),
            ) => {
                // Unwrap the timeout layer first.  If no chunk arrived within
                // CHUNK_STALL_TIMEOUT the TCP connection is likely dead — flush
                // partial progress and bubble up an error so do_segment_with_retry
                // can resume from a fresh connection.
                let chunk = match result {
                    Ok(c) => c,
                    Err(_) => {
                        if provisional.is_none() {
                            let checkpoint = async {
                                file.flush().await?;
                                sync_gate.sync_now(file.get_ref()).await?;
                                update_seg_state(seg_states, seg_idx, seg_downloaded);
                                db
                                    .update_segment_progress_bounded(
                                        task_id, seg_idx, seg_downloaded, seg_start, spawn_gen,
                                    )
                                    .await?;
                                Ok::<(), DownloadError>(())
                            }.await;
                            if let Err(cleanup_error) = checkpoint {
                                crate::logger::report_warning("http-coordinator", "persist segment after stall", &cleanup_error);
                                update_seg_state(seg_states, seg_idx, durable_offset);
                            }
                        }
                        let stall_secs = if reconnect_hostile.load(Ordering::Relaxed) {
                            CHUNK_STALL_TIMEOUT_HOSTILE.as_secs()
                        } else {
                            CHUNK_STALL_TIMEOUT.as_secs()
                        };
                        break 'body Err(DownloadError::Other(format!(
                            "segment {seg_idx} stalled: no data received for {stall_secs}s"
                        )));
                    }
                };
                match chunk {
                    Some(Ok(bytes)) => {
                        if bytes.is_empty() {
                            continue;
                        }
                        if let Some(remaining) = &mut verified_remaining
                            && let Err(error) = crate::http_exchange::check_verified_range_chunk(
                                remaining, bytes.len(), &mut stream, cancel, CHUNK_STALL_TIMEOUT,
                            ).await
                        {
                            break 'body Err(error);
                        }
                        // --- Boundary check BEFORE writing ---
                        // Read the possibly-shrunk end_byte from shared state.
                        if let Ok(states) = seg_states.lock()
                            && let Some(pos) = seg_state_pos(&states, seg_idx) {
                                effective_end = states[pos].end_byte;
                            }

                        // Calculate the write budget.
                        let current_pos = seg_start + seg_downloaded;
                        let budget = (write_limit(effective_end) - current_pos + 1).max(0) as usize;
                        let write_len = bytes.len().min(budget);

                        if write_len == 0 {
                            // Reached the (possibly shrunk) boundary — stop.
                            if verified_remaining.is_some_and(|remaining| remaining > 0) {
                                continue;
                            }
                            boundary_reached = true;
                            break 'body Ok(());
                        }

                        let write_slice = &bytes[..write_len];

                        // --- Speed limiter: write in sub-chunks as tokens allow ---
                        // 令牌等待与取消竞速：低限速 + 多 worker 时一个 chunk 要等
                        // 数秒，暂停/删除不能被挡在 select 分支体外。
                        let mut offset = 0usize;
                        while offset < write_len {
                            let remaining = (write_len - offset) as u64;
                            let allowed = tokio::select! {
                                _ = cancel.cancelled() => {
                                    if provisional.is_some() {
                                        break 'body Err(DownloadError::Cancelled);
                                    }
                                    // 已写入的子块计入进度，与上方取消分支的落库一致。
                                    let written = offset as i64;
                                    seg_downloaded += written;
                                    byte_counts.retained.fetch_add(written, Ordering::Relaxed);
                                    file.flush().await?;
                                    sync_gate.sync_now(file.get_ref()).await?;
                                    update_seg_state(seg_states, seg_idx, seg_downloaded);
                                    db
                                        .update_segment_progress_bounded(
                                            task_id, seg_idx, seg_downloaded, seg_start, spawn_gen,
                                        )
                                        .await?;
                                    return Err(DownloadError::Cancelled);
                                }
                                allowed = speed_limiter.consume(remaining) => allowed,
                            };
                            let end = offset + allowed as usize;
                            let write_started = Instant::now();
                            let written = file.write_all(&write_slice[offset..end]).await;
                            sync_gate.stats().record_write(write_started);
                            if let Err(error) = written {
                                break 'body Err(error.into());
                            }
                            if let Some(progress) = &mut provisional {
                                progress.advance((end - offset) as i64);
                            }
                            offset = end;
                        }

                        seg_downloaded += write_len as i64;
                        if provisional.is_none() {
                            byte_counts.retained.fetch_add(write_len as i64, Ordering::Relaxed);
                            update_seg_state(seg_states, seg_idx, seg_downloaded);
                        }

                        if let Some(remaining) = verified_remaining {
                            if remaining == 0 {
                                break 'body Ok(());
                            }
                            // A split may shrink the write budget, but the original
                            // response still needs verification through its end.
                            continue;
                        }

                        // 边界截断：仅 flush 页缓存，DB 满段写统一走循环后完成路径
                        // （覆盖式 fdatasync → update_segment_progress_bounded），
                        // 避免「环内先写 DB、fsync 在 break 后」违反 BUG-COORD-FSYNC。
                        if write_len < bytes.len() {
                            boundary_reached = true;
                            file.flush().await?;
                            break 'body Ok(());
                        }

                        // --- DB persistence (periodic) ---
                        // 落库前必须保证偏移已 fdatasync 落盘：DB 记录的偏移是 resume
                        // 的信任来源，若只 flush（用户态→页缓存）就落库，掉电后该区间
                        // 在盘上仍是预分配的 0，resume 据 DB 跳过 → 永久空洞且骗过完整性
                        // 检查（BUG-COORD-FSYNC）。
                        //
                        // 但 fdatasync 刷的是【整个文件 inode】的脏页，与 fd 无关——64 段
                        // 各自每 3s fsync 是重复整盘刷写。FileSyncGate 把它合并为全局每
                        // MIN_SYNC_GAP 至多一次、并放到阻塞线程池里做（本 worker 不等它，
                        // 继续读 socket），仅把【已被某次已完成 fsync 覆盖】的快照提交为
                        // durable_offset；未覆盖的最早快照留在 pending_snap，下个周期再判
                        // （保留最早而非最新：慢盘上 fsync 超过一个周期时水位仍必然推进）。
                        if last_db_save.elapsed().as_secs() >= DB_SAVE_INTERVAL_SECS {
                            if let Some(error) = sync_gate.failure() {
                                return Err(error.into());
                            }
                            file.flush().await?;
                            let snap = seg_downloaded;
                            let snap_t = Instant::now();
                            let prev_durable = durable_offset;
                            let covered = |t: Instant| {
                                sync_gate.last_completed_start().is_some_and(|s| s >= t)
                            };
                            match pending_snap {
                                Some((off, t)) if covered(t) => {
                                    durable_offset = off;
                                    pending_snap = Some((snap, snap_t));
                                }
                                Some(_) => {}
                                None => pending_snap = Some((snap, snap_t)),
                            }
                            let handle = match &sync_handle {
                                Some(handle) => Arc::clone(handle),
                                None => {
                                    let handle = Arc::new(
                                        file.get_ref().try_clone().await?.into_std().await,
                                    );
                                    sync_handle = Some(Arc::clone(&handle));
                                    handle
                                }
                            };
                            sync_gate.kick_background(&handle);
                            // 仅在 durable 水位推进时写入汇聚表；coordinator 批量落库。
                            if durable_offset != prev_durable {
                                durable_progress
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(seg_idx, durable_offset);
                            }
                            last_db_save = Instant::now();
                        }
                    }
                    Some(Err(e)) => {
                        if provisional.is_some() {
                            break 'body Err(DownloadError::Request(e));
                        }
                        let checkpoint = async {
                            file.flush().await?;
                            sync_gate.sync_now(file.get_ref()).await?;
                            update_seg_state(seg_states, seg_idx, seg_downloaded);
                            db
                                .update_segment_progress_bounded(
                                    task_id, seg_idx, seg_downloaded, seg_start, spawn_gen,
                                )
                                .await?;
                            Ok::<(), DownloadError>(())
                        }.await;
                        if let Err(cleanup_error) = checkpoint {
                            crate::logger::report_warning("http-coordinator", "persist segment after read failure", &cleanup_error);
                            update_seg_state(seg_states, seg_idx, durable_offset);
                        }
                        return Err(DownloadError::Request(e));
                    }
                    None => break 'body if verified_remaining.is_some_and(|n| n != 0) {
                        Err(DownloadError::UnverifiedSource)
                    } else {
                        Ok(())
                    },
                }
            }
        }
    };

    if let Err(error) = body_result {
        // Discard bytes still buffered in userspace, but wait for any submitted
        // write before retrying this range with a fresh file handle.
        if provisional.is_some()
            && let Err(cleanup_error) = file.get_mut().flush().await
        {
            crate::logger::report_warning(
                "http-coordinator",
                "drain writes for rejected range",
                &cleanup_error,
            );
        }
        return Err(error);
    }

    drop(_active_response);
    // 段完成态落库前必须有覆盖式 fdatasync（BUG-COORD-FSYNC）：
    // coordinator 把 Completed 段视为永久完成、resume 时绝不重取——若此处不
    // 持久化，崩溃/掉电后会留下 "DB 完成但磁盘为 0" 的空洞且通过完整性检查。
    // 合并闸把尾部多段同时完成的 fsync 风暴收敛为少数几次整盘刷。
    // 放在下方 fadvise(DONTNEED) 之前，使已落盘的干净页可被安全丢弃。
    file.flush().await?;
    let snap_t = Instant::now();
    sync_gate.sync_covering(file.get_ref(), snap_t).await?;

    // --- Truncation / short-read detection ---------------------------------
    // 若循环并非因抵达段边界而退出（boundary_reached == false），且未被取消，
    // 则唯一的退出途径是 `None`（流被干净地提前关闭）。此时若仍未写满目标
    // 区间，说明服务器在没有错误帧的情况下截断了响应体——这是大文件尾部
    // 常见的 CDN 故障模式，会被 206 状态码与无错误的流结束所掩盖。
    //
    // 重新读取共享状态里可能已被 split 收窄的 end_byte：若 split 恰好把边界
    // 收窄到我们停下的位置，本段实际已完成，不应误报截断。
    if provisional.is_none() && !boundary_reached && !cancel.is_cancelled() {
        if let Ok(states) = seg_states.lock()
            && let Some(pos) = seg_state_pos(&states, seg_idx)
        {
            effective_end = states[pos].end_byte;
        }
        let next_pos = seg_start + seg_downloaded;
        if next_pos <= write_limit(effective_end) {
            // 已写到磁盘的部分进度已通过 update_seg_state / update_segment_progress
            // 在循环内持久化（见 DB_SAVE_INTERVAL_SECS 分支）。这里仅补一次落库，
            // 确保 do_segment_with_retry 以 seg_start + downloaded_bytes 续传本段，
            // 而非从头重下，也不污染已下载字节计数。
            update_seg_state(seg_states, seg_idx, seg_downloaded);
            db.update_segment_progress_bounded(
                task_id,
                seg_idx,
                seg_downloaded,
                seg_start,
                spawn_gen,
            )
            .await?;
            return Err(DownloadError::Other(format!(
                "segment {} truncated: received {} bytes, expected {} (server closed stream early)",
                seg_idx,
                next_pos - actual_start,
                write_limit(effective_end) - actual_start + 1
            )));
        }
    }

    // Linux: posix_fadvise(FADV_DONTNEED) 通知内核释放已完成段的页缓存，
    // 防止大文件下载过程中页缓存无限增长占满内存。
    // 参考 aria2 的 readDataDropCache() 策略。
    // posix_fadvise 仅为内核提供提示，不阻塞，无需 spawn_blocking。
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let fd = file.get_ref().as_raw_fd();
        match (
            libc::off_t::try_from(seg_start),
            libc::off_t::try_from(seg_downloaded),
        ) {
            (Ok(offset), Ok(len)) => {
                // SAFETY: file 在调用期间持有有效 fd；偏移与长度均可用 off_t 表示。
                let error =
                    unsafe { libc::posix_fadvise(fd, offset, len, libc::POSIX_FADV_DONTNEED) };
                // posix_fadvise 直接返回错误码，不设置 errno；提示失败不撤销下载成功。
                if error != 0 {
                    log_info!(
                        "[coordinator] posix_fadvise(DONTNEED) failed: {}",
                        std::io::Error::from_raw_os_error(error)
                    );
                }
            }
            _ => log_info!("[coordinator] skip posix_fadvise: range exceeds off_t"),
        }
    }

    update_seg_state(seg_states, seg_idx, seg_downloaded);
    db.update_segment_progress_bounded(task_id, seg_idx, seg_downloaded, seg_start, spawn_gen)
        .await?;
    if let Some(progress) = &mut provisional {
        byte_counts
            .retained
            .fetch_add(progress.written, Ordering::Relaxed);
        progress.written = 0;
    }

    Ok(seg_downloaded)
}

/// Only local persistence failures can replace cancellation during shutdown.
pub(super) fn record_shutdown_worker_event(
    event: WorkerEvent,
    final_error: &mut Option<DownloadError>,
) {
    if let WorkerEvent::Failed { error, .. } = event {
        if matches!(error, DownloadError::Io(_) | DownloadError::Db(_)) {
            if matches!(final_error, None | Some(DownloadError::Cancelled)) {
                *final_error = Some(error);
            } else {
                crate::logger::report_warning(
                    "http-coordinator",
                    "persist another segment during shutdown",
                    &error,
                );
            }
        } else {
            tracing::debug!(%error, "HTTP worker exited while coordinator was stopping");
        }
    }
}

impl WorkerSpawnCtx {
    /// 新建一个 worker（分配 channel + spawn task），返回其分配通道与句柄。
    pub(super) fn spawn(
        &self,
        worker_id: usize,
    ) -> (mpsc::Sender<WorkerAssignment>, tokio::task::JoinHandle<()>) {
        let (assign_tx, assign_rx) = mpsc::channel::<WorkerAssignment>(4);
        let handle = spawn_worker(
            worker_id,
            assign_rx,
            self.event_tx.clone(),
            self.task_id.clone(),
            self.url.clone(),
            self.dest.clone(),
            self.temp_file_guard.clone(),
            self.planned_total.clone(),
            self.size_is_estimate,
            self.first_validators.clone(),
            self.nodes.clone(),
            self.worker_cancel.clone(),
            self.conn_sensitive.clone(),
            self.reconnect_hostile.clone(),
            self.range_verdict.clone(),
            self.byte_counts.clone(),
            self.generation_evidence.clone(),
            self.request_path.clone(),
            self.seg_states.clone(),
            self.db.clone(),
            self.speed_limiter.clone(),
            self.spec.clone(),
            self.etag.clone(),
            self.last_modified.clone(),
            self.sync_gate.clone(),
            self.durable_progress.clone(),
            self.scope,
            self.spawn_gen,
        );
        (assign_tx, handle)
    }
}
