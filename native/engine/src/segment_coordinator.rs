//! IDM-style dynamic segment coordinator.
//!
//! Instead of spawning a fixed set of segment tasks and waiting for them all to
//! finish, the coordinator manages a pool of **workers** that are assigned
//! segments on demand.  When a worker finishes its segment, it asks the
//! coordinator for more work — which may be an existing pending segment or a
//! **newly created** segment obtained by splitting the largest in-progress
//! segment in half (the *in-half division rule*).
//!
//! This achieves two key IDM-style behaviours:
//! 1. **Connection reuse** — TCP/TLS connections stay alive across segments.
//! 2. **Dynamic segmentation** — slow segments are split at runtime so idle
//!    workers can help.
//!
//! ## Invariants
//!
//! After every mutation of the segment map, these invariants hold:
//! - The union of all `[start_byte, end_byte]` ranges covers `[0, total_bytes-1]`
//!   exactly, with no gaps and no overlaps.
//! - `next_index` is strictly greater than any existing segment index.
//! - Every segment's `downloaded_bytes <= end_byte - start_byte + 1`.
//!
//! ## Crash safety
//!
//! On resume, the segment map is rebuilt from DB rows.  A split that was
//! persisted to DB but whose worker never started is restored as `Pending`.
//! A split whose parent's `end_byte` was updated but the new child row wasn't
//! written yet results in a gap — the integrity check at the end of download
//! catches this and the task retries from scratch.

mod conn_caps;
mod file_sync;
mod peer;
mod ramp;
mod report;
mod split;
mod worker;
// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;

use crate::conn_policy::domain_conn_cap;
use crate::segment_advisor::SEGMENT_HARD_CAP;
pub(crate) use conn_caps::clear_domain_conn_caps;
pub use conn_caps::count_domain_conn_policies;
pub(crate) use conn_caps::domain_conn_hint;
pub(crate) use conn_caps::load_domain_conn_caps;
#[cfg(test)]
pub(crate) use conn_caps::record_domain_conn_cap;
pub(crate) use conn_caps::record_domain_conn_cap_persist;
pub(crate) use conn_caps::record_domain_conn_hint_persist;
use file_sync::FileSyncGate;
use file_sync::preallocate_file_len;
use file_sync::take_durable_progress_rows;
use file_sync::truncate_stale_tail;
use file_sync::written_high_water;
use ramp::FreezeState;
use ramp::HINT_UNCAP_MAX;
use ramp::LIMITER_SATURATION_FLOOR;
use ramp::RAMP_COLLAPSE_FACTOR;
use ramp::RAMP_IMPROVE_FACTOR;
use ramp::RAMP_INITIAL_WORKERS;
use ramp::RAMP_MIN_EVAL_WINDOW_MS;
use ramp::RAMP_PEAK_DECAY;
use ramp::RAMP_SHRINK_EVAL_WINDOWS;
use ramp::RAMP_SHRINK_STRIKES;
use ramp::RAMP_SOFT_PROBE_COOLDOWN_TICKS;
use ramp::RAMP_TICK_SECS;
use ramp::RampVerdict;
use ramp::freeze_verdict_next_state;
use ramp::hint_uncap_ceiling;
use ramp::in_task_uncap_ceiling;
use ramp::ramp_verdict;
use ramp::should_shrink;
use ramp::soft_probe_eval_transition;
use ramp::soft_probe_ready;
use report::ReplacementByteCounts;
pub use report::ReportScope;
use report::SegmentByteCounts;
use report::UI_REPORT_INTERVAL_MS;
use report::flush_source_bytes;
use report::sample_run_source_bytes;
use report::sampled_http_runtime;
use report::sync_downloaded_from_shared;
use report::update_seg_state;
use split::LiveSegment;
use split::MIN_SPLIT_BYTES;
use split::PROACTIVE_SPLIT_INTERVAL_SECS;
use split::TAIL_MIN_SPLIT_BYTES;
use split::all_done;
use split::build_fresh_segments;
use split::dynamic_min_split_bytes;
use split::find_next_pending_only;
use split::find_next_work;
use split::persist_segment_change;
use split::rebuild_seg_states;
use split::send_split_event;
use split::split_cost;
use split::try_proactive_split;
use split::try_split_largest;
use split::validate_coverage;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use worker::RANGE_FAMILY_DISCARD_MAX;
use worker::RANGE_VERDICT_PROBING;
use worker::RANGE_VERDICT_SUPPORTED;
use worker::RANGE_VERDICT_UNKNOWN;
use worker::RANGE_VERDICT_UNSUPPORTED;
use worker::WorkerAssignment;
use worker::WorkerEvent;
use worker::WorkerSpawnCtx;
use worker::absorb_pending_into_open_stream;
use worker::record_shutdown_worker_event;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

mod file_layout;
mod multipath;
mod request_path;
mod splice_audit;

use request_path::RequestPath;

use crate::cdn::NodePool;
use crate::db::Db;
use crate::error::{DownloadError, RangeRejection};
use crate::events::{EngineEvent, EventSink};
use crate::http_exchange::is_server_rejection;
use crate::job::ProgressSender;
use crate::job::{ProgressUpdate, SegmentProgressInfo};
use crate::logger::log_info;
use crate::model::SourceBytes;
use crate::speed_limiter::SpeedLimiter;
use crate::temp_file_guard::TempFileGuard;
use crate::transfer_activity::{TransferGuard, TransferTracker};

// ---------------------------------------------------------------------------
// 就地扩容（BUG-HTTP-HINT-UNDERSIZED）
// ---------------------------------------------------------------------------

/// 多段下载途中，服务器在 206 `Content-Range` 分母里自报的真实总大小大于当前
/// 规划时（[`DownloadError::TrueSizeLarger`]），coordinator【就地扩容】：延长
/// 预分配、追加尾段 Pending、更新共享 planned_total——已下数据零丢弃。本常量是
/// 单次下载内接受的最大扩容次数：防御【仍在渐进上传】的文件持续增长（或病态
/// 服务器无限膨胀分母）导致永不收敛。超限则任务以 TrueSizeLarger 显式失败
/// （status=4）——DB 段行与临时文件【保留】，用户重试时 resume 会重新 probe
/// 真实大小接着下，进度不丢。3 次足以覆盖"上传恰好在下载期间收尾"的常见情形。
const MAX_SIZE_EXPANSIONS: u32 = 3;

/// 记录单连接限制并异步落盘。
pub(crate) fn record_single_conn_domain_persist(url: &str, db: &Db) {
    record_domain_conn_cap_persist(url, 1, db);
}

/// 检查某域名是否被限制为单连接（且未过期）。
pub(crate) fn is_single_conn_domain(url: &str) -> bool {
    domain_conn_cap(url) == Some(1)
}

/// 尾部相对阈值分母：`remaining < total / 该值` 视为“接近末尾”。50 = 末尾 2%。
/// 与绝对阈值 `worker_cap × MIN_SPLIT_BYTES` 以 AND 组合构成 [`is_tail`] 判据。
/// 初值待真实大文件下载校验：偏早（过度冻结）调大，偏晚（仍见骤降）调小。
const TAIL_FRACTION_DENOM: i64 = 50;

/// 收缩验证结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShrinkEval {
    /// 证据不足，继续观察。
    Pending,
    /// 收缩后吞吐回升：确是连接数惩罚，保留收缩。
    Confirmed,
    /// 收缩没有带来回升：撤销收缩。
    Revert,
}

/// 收缩验证判据：`shrunk_bps` 为触发收缩那一窗的吞吐，`best_bps` 为收缩后各
/// 完整窗口的最高吞吐，`windows` 为已观察的完整窗口数。
fn shrink_eval_verdict(shrunk_bps: f64, best_bps: f64, windows: u32) -> ShrinkEval {
    if best_bps > shrunk_bps * RAMP_IMPROVE_FACTOR {
        ShrinkEval::Confirmed
    } else if windows >= RAMP_SHRINK_EVAL_WINDOWS {
        ShrinkEval::Revert
    } else {
        ShrinkEval::Pending
    }
}

/// 尾部判据：剩余量既不足以给每个目标连接一个整段（工作饥饿），又已接近文件
/// 末尾。两条件 **AND** 缺一不可：
/// - 仅绝对项会让小/中文件（total < `worker_cap` × [`MIN_SPLIT_BYTES`]）从第 0
///   字节起恒判尾部，使其真实惩罚检测整体失效；相对项排除此误判。
/// - 仅相对项在巨型文件上会远未工作饥饿就判尾部，过早冻结；绝对项收窄之。
///
/// 进入尾部后 coordinator 冻结连接额度、短路自适应收缩/学习（见 ramp tick），
/// 保持当前连接数持续下载剩余字节，消除下载尾段的速度骤降。
fn is_tail(remaining: i64, worker_cap: usize, total: i64) -> bool {
    remaining < worker_cap as i64 * MIN_SPLIT_BYTES && remaining < total / TAIL_FRACTION_DENOM
}

/// 扩容门：未冻结、无连接敏感信号、额度已用满、未达上限，且【本窗口未发生收缩】。
/// `shrunk_this_tick` 根治同窗口 shrink→re-expand 震荡。
fn should_expand(
    frozen: bool,
    conn_sensitive: bool,
    alive: usize,
    allowed: usize,
    cap: usize,
    shrunk_this_tick: bool,
) -> bool {
    !frozen && !conn_sensitive && alive >= allowed && allowed < cap && !shrunk_this_tick
}

/// ramp 起步额度：无正面提示 → 保守的 [`RAMP_INITIAL_WORKERS`]；命中同域名
/// 正面提示（此前任务无拒绝维持过的规模）→ 直接以该规模起步（仍受
/// `worker_cap` 约束）。提示只抬起点，不改变 ramp 的评估/扩容/回滚语义。
fn initial_allowed_workers(worker_cap: usize, hint: Option<i32>) -> usize {
    let base = match hint {
        Some(h) if h as usize > RAMP_INITIAL_WORKERS => h as usize,
        _ => RAMP_INITIAL_WORKERS,
    };
    worker_cap.min(base).max(1)
}

/// 持续劣化收缩后的冻结状态。Active 至少进入 Soft 冷却，阻止下一完整 tick
/// 立即倍增回原额度；已经处于 Soft/Hard 时说明冷却或试探期间仍在劣化，升级 Hard。
fn sustained_shrink_next_state(current: FreezeState, task_probes_used: u32) -> FreezeState {
    if matches!(current, FreezeState::Active) {
        freeze_verdict_next_state(task_probes_used)
    } else {
        FreezeState::Hard
    }
}

/// 任务尾正面学习规模：取「被接受过的规模」与「受益过的规模」之较小者，
/// 防止 Freeze 不回滚场景下跨任务棘轮抬升 hint。
fn beneficial_hint_scale(proven_scale: usize, beneficial_scale: usize) -> usize {
    proven_scale.min(beneficial_scale)
}

/// DB save interval — matches downloader.rs.
const DB_SAVE_INTERVAL_SECS: u64 = 3;

/// Retry constants for segment downloads.
///
/// 大文件下载（>1GB）最多 32 个分段并发，每个分段独立受 stall 检测。
/// 网络抖动时任何一个分段重试耗尽都会导致整个任务失败。
/// 5 次重试（含指数退避：2s/4s/8s/16s）给予充足的恢复窗口，
/// 总容忍时间从 ~36s 提升到 ~80s，大幅降低大文件下载因瞬时网络问题而中断的概率。
const MAX_RETRIES: u32 = 5;

/// 多 CDN 钉定节点租约的段内重试预算（收紧版 MAX_RETRIES）。
///
/// SYS 单节点时段内重试是唯一自愈手段，值得 5 次 × 指数退避（~80s）的耐心；
/// 钉定节点死亡时同样耐心意味着 ~30s×3 次才被踢——架空快速故障切换
///（#127 主诉求之一）。钉定租约上抛廉价：coordinator 立即回收段重派，
/// 下一次租借自然落到健康节点，故只留一次带短退避的就地重试（吸收单次
/// 网络抖动），失败即上抛交给节点池切换。
const PINNED_NODE_MAX_RETRIES: u32 = 2;

/// 本窗口是否 app-limited（BBR 语义）：限速已启用、窗口内限速器确实让连接
/// 等过令牌（`throttle_waits_delta > 0`），且任务吞吐已贴近限速值。直连比
/// 限速值还慢时令牌恒有余量、不会等待，连接受链路而非限速器约束，此时仍应
/// 采样并探索代理。
fn window_app_limited(limit_bps: u64, throttle_waits_delta: u64, throughput_bps: f64) -> bool {
    limit_bps > 0
        && throttle_waits_delta > 0
        && throughput_bps >= LIMITER_SATURATION_FLOOR * limit_bps as f64
}

/// SYS 租约是否具备「传输失败快速放手」资格：Auto 多路径下存在与 SYS 不同的
/// 存活备选路径、改道配额未耗尽（`sys_fallback_available`），且该段不是
/// 开放式首段 / plain GET 生命线（配额型端点只允许留在起飞路径、重连可能
/// 被拒，永远保持完整预算）。
fn sys_fast_release(sys_fallback_available: bool, open_ended: bool, no_range: bool) -> bool {
    sys_fallback_available && !open_ended && !no_range
}

/// 单段瞬时失败隔离次数上限：段内重试耗尽后、其它连接仍健康时，同一段最多
/// 回队列重派这么多次；再失败按原语义上抛（整任务失败交由自动重试）。
const SEGMENT_TRANSIENT_REQUEUE_MAX: u32 = 3;

/// 所有分段连接被限流后，以单连接续传的退避预算（5s / 10s / 15s）。
const ALL_REJECTED_REVIVE_MAX: u32 = 3;
const ALL_REJECTED_REVIVE_BASE_DELAY: Duration = Duration::from_secs(5);

/// 单个 chunk 的读取超时（stall detection）。如果超过此时间没有收到任何数据，
/// 视为连接停滞，返回错误触发 retry 机制（断开旧连接，用 Range 请求从断点续传）。
/// 5 秒足够容忍正常的 CDN 抖动，又能快速从真正卡死的连接中恢复。
/// 这解决了大文件下载到 98%+ 时 TCP 连接卡死、速度趋近 0 的问题。
const CHUNK_STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// 配额型端点（发生过开放式首段吸收合并 → 新连接必被拒，重连 = 判死任务）的
/// 停滞容忍。对这类唯一存活流，掐流的代价是无限大，宁可多等也不轻易断开。
/// 取值对齐 aria2 的读超时默认值（`--timeout`，OptionHandlerFactory.cc 定义
/// 60s；aria2 甚至默认禁用低速断开 `--lowest-speed-limit=0`）。普通服务器仍用
/// 上方 5s 快速回收死连接——重连廉价，且我们的尾段抢救依赖快速回收。
const CHUNK_STALL_TIMEOUT_HOSTILE: Duration = Duration::from_secs(60);

/// fdatasync 合并闸的最小间隔：全局每 2s 至多触发一次整盘 fdatasync。
///
/// 取值略小于 [`DB_SAVE_INTERVAL_SECS`]（3s），确保每个落库周期内仍有一次新鲜
/// fsync 覆盖，同时把 64 段各自每 3s 的冗余整盘 fsync 合并为全局约每 2–3s 一次。
const MIN_SYNC_GAP: Duration = Duration::from_secs(2);

struct GateState {
    /// 是否有一次 fdatasync 正在进行（串行化并发请求，避免重复整盘刷）。
    syncing: bool,
    /// 最近一次【已完成】fdatasync 的起始时刻；None 表示尚无任何 fsync。
    last_completed_start: Option<Instant>,
    /// 后台 fdatasync 失败（磁盘 I/O 错误、空间耗尽）：不会自愈，所有 worker
    /// 在下个落库周期据此上抛。
    failure: Option<(std::io::ErrorKind, String)>,
}

// ---------------------------------------------------------------------------
// Segment state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegState {
    /// Segment exists but no worker is downloading it yet.
    Pending,
    /// A worker is actively downloading this segment.
    Active,
    /// 对端通道持有（见 [`peer`]）；不算 HTTP 连接，也不会被拆分。
    External,
    /// Segment has been fully downloaded.
    Completed,
}

/// Result of `find_next_work`: an assignment plus optionally the index of the
/// parent segment that was shrunk by a split (for targeted DB persistence).
struct NextWork {
    assignment: WorkerAssignment,
    /// If this work came from an in-half split, this is the index of the
    /// segment that was shrunk.  `None` when reusing an existing Pending segment.
    split_parent: Option<i32>,
}

/// 本次 coordinator generation 中仍在读取 body 的已验证响应数。
///
/// 历史进度或已完成响应不能证明当前并发中仍有请求成功。学习域名上限时，
/// 403/429 必须与另一个已通过 Range、validator、大小和编码校验的存活响应并存。
#[derive(Default)]
struct GenerationEvidence {
    tracker: TransferTracker,
    /// 本次 generation 内是否有任一响应携带 ETag（强 validator，逐段比对过）。
    etag_seen: AtomicBool,
    /// 本次 generation 内是否有任一响应携带 Last-Modified。
    lm_seen: AtomicBool,
    /// 是否出现过「Last-Modified 变了、却因 Content-Range 总大小与起点一致而被当作
    /// CDN edge 时钟差异容忍」的情形——版本可能已变但 HTTP 层判不出。
    lm_drift_tolerated: AtomicBool,
}

impl GenerationEvidence {
    fn has_active_response(&self) -> bool {
        self.tracker.active() > 0
    }

    fn can_learn_conn_cap(&self, server_rejection: bool) -> bool {
        server_rejection && self.has_active_response()
    }

    fn response_started(&self, index: i32) -> TransferGuard {
        self.tracker.start(index)
    }

    /// 记录一个成功响应携带的版本标识（空串 = 缺失）。
    fn note_response_validators(&self, etag: &str, last_modified: &str) {
        if !etag.is_empty() {
            self.etag_seen.store(true, Ordering::Relaxed);
        }
        if !last_modified.is_empty() {
            self.lm_seen.store(true, Ordering::Relaxed);
        }
    }

    /// 记录一次被容忍的 Last-Modified 漂移。
    fn note_lm_drift_tolerated(&self) {
        self.lm_drift_tolerated.store(true, Ordering::Relaxed);
    }

    /// 完成前是否值得做一次内容采样审计（见 [`splice_audit`]）。仅在「确有嫌疑」时
    /// 为真：没有任何 ETag 逐段比对过，且 ①探测基线带 ETag 却被分段 206 全部剥离，
    /// ②基线只有 Last-Modified 却被剥离，或 ③出现过被容忍的 Last-Modified 漂移。
    /// 从未有过任何版本基线、响应也无 validator 的任务（hint 无 validator）不审计。
    fn content_audit_warranted(&self, baseline_etag: &str, baseline_last_modified: &str) -> bool {
        if self.etag_seen.load(Ordering::Relaxed) {
            return false;
        }
        !baseline_etag.is_empty()
            || (!baseline_last_modified.is_empty() && !self.lm_seen.load(Ordering::Relaxed))
            || self.lm_drift_tolerated.load(Ordering::Relaxed)
    }
}

// ---------------------------------------------------------------------------
// Coordinator
// ---------------------------------------------------------------------------

/// Run the dynamic segment coordinator.
/// 成功时返回本次下载的【最终有效总大小】：当途中发生就地扩容（服务器 206
/// `Content-Range` 分母自报真实大小 > 规划，见 [`DownloadError::TrueSizeLarger`]）
/// 或 resume 漂移吸附时，可能不同于入参 `total_bytes`——调用方
/// （`run_download_inner`）须以返回值校准完整性检查与完成信号。
///
/// `scope`：子范围下载的任务级上报映射（见 [`ReportScope`]）；整任务路径
/// 传 [`ReportScope::whole_task`]。
///
///
/// This replaces the old "spawn N tasks and join" logic in
/// `download_multi_segment`.  The function signature is intentionally close to
/// the original so it can be swapped in with minimal changes.
#[allow(clippy::too_many_arguments)]
pub async fn run_coordinated_download(
    task_id: &str,
    url: &str,
    dest: &Path,
    total_bytes: i64,
    // `total_bytes` 是否为【未经 probe 验证的估计值】（fresh hint 模式）。透传至
    // do_segment 决定 Content-Range 分母的扩容容差（估计值→零容差）。
    size_is_estimate: bool,
    initial_segment_count: i32,
    nodes: Arc<NodePool>,
    db: &Db,
    progress_tx: &ProgressSender,
    cancel_token: &CancellationToken,
    speed_limiter: &SpeedLimiter,
    spec: &Arc<crate::http_exchange::DownloadSpec>,
    sink: &dyn EventSink,
    etag: &str,
    last_modified: &str,
    scope: ReportScope,
    spawn_gen: i64,
    // 是否允许 hint 解封抬高 worker_cap：仅 Auto 默认档（segment_count<=0 且
    // auto_max_connections 等于引擎默认值）为 true；用户显式段数或自定义上限
    // 时 false，尊重其设定的天花板。
    allow_hint_uncap: bool,
    // `ProxyMode::Auto` 任务的多路径上下文（None = 非 Auto/无候选/一次性
    // failover 链路——单路径，只做连接窗口采样与均衡拆分）。
    auto_proxy: Option<Arc<crate::auto_proxy::AutoProxyCtx>>,
    // 多网卡聚合输入（None = 功能关闭）。额外链路在后台规划，首个完整 ramp
    // 窗口挂入节点池，不推迟首连接。
    multi_nic: Option<Arc<crate::multi_nic::MultiNicInput>>,
    // 对端数据源（None = 只用源站）。
    peer_source: Option<Arc<dyn crate::peer_source::PeerSource>>,
) -> Result<i64, DownloadError> {
    // ----- 0. Defensive checks ------------------------------------------------
    if total_bytes <= 0 {
        return Err(DownloadError::Other(format!(
            "coordinator: invalid total_bytes={total_bytes} for task {task_id}"
        )));
    }
    if initial_segment_count < 1 {
        return Err(DownloadError::Other(format!(
            "coordinator: invalid initial_segment_count={initial_segment_count} for task {task_id}"
        )));
    }
    // Every coordinator caller shares this write boundary.  This is especially
    // important for DASH multi-segment downloads, which reach preallocation
    // before the single-stream downloader's directory preparation.
    crate::path_guard::ensure_parent(dest).await?;
    let temp_file_guard = TempFileGuard::acquire(dest, task_id).await?;

    // 段数钳制：保证每个新建分段至少覆盖 1 字节。build_fresh_segments 用
    // chunk = total_bytes / count；当 count > total_bytes 时 chunk=0，会生成大量
    // start>end 的空段，worker 据此发出非法 Range（如 bytes=0--1），分段永远无法
    // 被标记 Completed，整个下载**死循环**（实测：1 字节文件配 32 段必 hang）。
    // 生产路径通常在上游钳制，但此处作为 coordinator 自身的防御兜底（其防御检查
    // 此前只挡 total_bytes<=0 / count<1，漏了 count>total_bytes 这条）。
    let initial_segment_count = if (initial_segment_count as i64) > total_bytes {
        // total_bytes 在 count>total_bytes 时必然很小，可安全转 i32。
        total_bytes as i32
    } else {
        initial_segment_count
    };

    // A replacement must use an existing regular partial. Check the entry
    // before the Unix layout probe can open it for writing.
    let replacement_len = if spec.verifies_replacement() {
        match tokio::fs::symlink_metadata(dest).await {
            Ok(meta) if meta.is_file() => Some(meta.len() as i64),
            Ok(_) => return Err(DownloadError::UnverifiedSource),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(DownloadError::UnverifiedSource);
            }
            Err(error) => return Err(error.into()),
        }
    } else {
        None
    };

    // 落盘布局：非稀疏文件系统（FAT32 / exFAT SD 卡等）上整文件预分配与高偏移
    // 起写都要同步写零，起步延迟随文件大小线性增长（#974）。须先于建段：布局
    // 决定新建段数与续传完整性判据。
    let file_layout =
        file_layout::detect(dest, total_bytes as u64, replacement_len.is_some()).await?;
    if !file_layout.preallocates() {
        log_info!(
            "[coordinator] task {} 目标文件系统延伸需写零：不预分配，贴近 EOF 推进写入（窗口 {} 字节）",
            task_id,
            file_layout::FRONTIER_WINDOW_BYTES
        );
    }
    let rebuild_plan_count = file_layout.fresh_plan_count(initial_segment_count);

    // ----- 0.5 夺取段行布局属主权 --------------------------------------------
    // 必须先于 load_segments/建行：从这一刻起，旧 spawn 迟到的段进度写入
    // （update_segment_progress_bounded 的 epoch 存在性守卫）全类失效——
    // 不存在"重建后、夺权前"的空窗；持久化失败必须在启动 worker 前停止。
    db.set_segments_epoch(task_id, spawn_gen).await?;

    // ----- 1. Build initial segment map from DB or fresh calculation ---------
    let existing = db.load_segments(task_id).await?;
    let mut segments: BTreeMap<i32, LiveSegment> = BTreeMap::new();
    let mut next_index: i32;

    if existing.is_empty() {
        // Create fresh segments (uniform split).
        //
        // hint 模式（size_is_estimate，Range 未经 probe 验证）只规划【一个】
        // 覆盖全文件的段：首连接是不带 Range 的 plain GET，若首响应证实
        // Range 支持（RangeVerdict → SUPPORTED），ramp 补充循环会经
        // find_next_work 的动态拆分把这个大段逐步切给带 Range 的并发
        // worker（IDM 式先单流后升级）；若不支持，这个段本身就覆盖整个
        // 文件，plain GET 流一路下完——**不存在**"预切段在吸收合并落地前
        // 被旧预算截断"的竞速（预算从一开始就是全文件）。
        //
        // GrowOnWrite 布局同样只建一个段，原因不同：均匀分段的高偏移起点会立即
        // 触发大范围零填充，改由拆分逐个贴近前沿放出连接。
        let plan_count = if size_is_estimate {
            1
        } else {
            rebuild_plan_count
        };
        let (fresh, db_segs) = build_fresh_segments(plan_count, total_bytes);
        segments = fresh;
        db.insert_segments(task_id, &db_segs).await?;
        next_index = plan_count;
    } else {
        // Restore from DB (resume scenario).
        next_index = 0;
        for seg in &existing {
            let state = if seg.downloaded_bytes >= (seg.end_byte - seg.start_byte + 1) {
                SegState::Completed
            } else {
                SegState::Pending
            };
            segments.insert(
                seg.index,
                LiveSegment {
                    index: seg.index,
                    start_byte: seg.start_byte,
                    end_byte: seg.end_byte,
                    downloaded_bytes: seg.downloaded_bytes,
                    state,
                    rate_bps: None,
                },
            );
            if seg.index >= next_index {
                next_index = seg.index + 1;
            }
        }
    }

    // Verify the invariant: segment ranges must cover [0, total_bytes-1] exactly.
    //
    // When resuming, the freshly probed total_bytes may differ from the value
    // encoded in DB segment boundaries (e.g. CDN re-signing shifts Content-Length
    // by a few bytes, or the server file has genuinely changed size).
    //
    // Three distinct cases:
    //
    //  db_total == total_bytes
    //    → Exact match.  Trust DB segments as-is.
    //
    //  db_total < total_bytes  (server reports a *larger* file)
    //    → Two sub-cases distinguished by a tolerance threshold:
    //
    //      delta <= threshold  (CDN drift — Transfer-Encoding overhead,
    //                           dynamic header injection, signed-URL padding…)
    //        → The extra bytes the server "claims" are not real file content.
    //          Trust DB segments and correct tasks.total_bytes to db_total so
    //          the progress bar reaches exactly 100 % when segments complete.
    //
    //      delta > threshold  (file genuinely grew on the server)
    //        → The tail content is real and must be downloaded.  Rebuild
    //          segments from scratch using the new total_bytes so every byte
    //          is covered.  Without this, the tail would never be fetched,
    //          the file would be silently truncated, and the integrity check
    //          would still pass because it compares against the old db_total.
    //
    //  db_total > total_bytes  (server reports a *smaller* file)
    //    → Do NOT trust DB segments.  Requesting Range bytes beyond the server's
    //      actual EOF would return 416 Range Not Satisfiable.  Fall through with
    //      total_bytes so validate_coverage detects the mismatch and rebuilds
    //      segments to fit the new (smaller) file size.
    //
    // Threshold: same formula used in db::update_task_file_info_resume —
    //   1 % of db_total, capped at 1 MiB, floor 1 byte.
    // Keeping both thresholds in sync ensures the two layers never disagree
    // about whether a size change is "real".
    let mut effective_total_bytes = if !existing.is_empty() {
        // segments is non-empty here; max() will always return Some.
        let db_total = segments
            .values()
            .map(|s| s.end_byte + 1)
            .max()
            .unwrap_or(total_bytes); // unreachable, defensive only

        if db_total != total_bytes {
            if spec.verifies_replacement() {
                return Err(DownloadError::UnverifiedSource);
            }
            log_info!(
                "[coordinator] task {} total_bytes probe={} vs db_segments={}",
                task_id,
                total_bytes,
                db_total
            );
        }

        if db_total == total_bytes {
            // Exact match — nothing to do.
            db_total
        } else if db_total < total_bytes {
            // Server reports a larger file than what the DB segments cover.
            // Decide whether this is CDN drift or a genuine file growth.
            let threshold: i64 = if scope.strict_total {
                // 权威 total（轨对 scope）：任何不等即换轨/换画质/真变化，
                // 一律重建，绝不吸附。
                0
            } else {
                (db_total / 100).clamp(1, 1_048_576)
            };
            let delta = total_bytes - db_total;

            if delta <= threshold {
                // CDN drift — the extra bytes are not real file content.
                // Trust existing segments and snap tasks.total_bytes back to
                // db_total so the UI reaches 100 % on segment completion.
                log_info!(
                    "[coordinator] task {} probe={} db={} delta={} <= threshold={}: \
                     CDN drift, trusting DB segments",
                    task_id,
                    total_bytes,
                    db_total,
                    delta,
                    threshold
                );
                if scope.owns_task_total {
                    db.update_task_total_bytes(task_id, db_total).await?;
                }
                db_total
            } else {
                // Genuine file growth — the tail bytes are real and must be
                // fetched.  Rebuild segments from scratch using the new size.
                // This discards all prior progress, but keeping the old
                // segments would silently truncate the file.
                log_info!(
                    "[coordinator] task {} probe={} db={} delta={} > threshold={}: \
                     file genuinely grew, rebuilding segments to avoid tail truncation",
                    task_id,
                    total_bytes,
                    db_total,
                    delta,
                    threshold
                );
                db.delete_segments(task_id).await?;
                let (fresh, db_segs) = build_fresh_segments(rebuild_plan_count, total_bytes);
                segments = fresh;
                db.insert_segments(task_id, &db_segs).await?;
                next_index = rebuild_plan_count;
                if scope.owns_task_total {
                    db.update_task_total_bytes(task_id, total_bytes).await?;
                }
                // Return early — segments are already valid, skip validate_coverage.
                // Re-run pre-allocation and workers with total_bytes.
                total_bytes
            }
        } else {
            // db_total > total_bytes: server file is smaller than DB segments cover.
            // Using db_total would issue Range requests past EOF → 416 errors.
            // Use total_bytes so validate_coverage below detects the mismatch
            // and resets segments to the current file size.
            log_info!(
                "[coordinator] task {} DB segments cover {} bytes but server reports only {}; \
                 resetting segments to avoid out-of-range requests",
                task_id,
                db_total,
                total_bytes
            );
            total_bytes
        }
    } else {
        total_bytes
    };

    if let Err(msg) = validate_coverage(&segments, effective_total_bytes) {
        if spec.verifies_replacement() {
            return Err(DownloadError::UnverifiedSource);
        }
        log_info!(
            "[coordinator] task {} segment coverage invalid: {}. Resetting all segments.",
            task_id,
            msg
        );
        // Coverage is broken (e.g. partial split persisted before crash, or file
        // size changed so db_total > total_bytes above).
        // Safest recovery: wipe segments and start fresh.
        db.delete_segments(task_id).await?;
        let (fresh, db_segs) = build_fresh_segments(rebuild_plan_count, total_bytes);
        segments = fresh;
        db.insert_segments(task_id, &db_segs).await?;
        next_index = rebuild_plan_count;
        // update_task_total_bytes may have set tasks.total_bytes to db_total earlier
        // (db_total <= total_bytes path).  After a fresh reset the canonical size is
        // total_bytes (from probe), so re-sync.
        if scope.owns_task_total {
            db.update_task_total_bytes(task_id, total_bytes).await?;
        }
    }

    // Integrity check for resumed files: verify the file on disk is intact.
    //
    // 重要局限性（避免给维护者制造虚假安全感）：本检查只能基于**文件大小**判断，
    // 而多段下载会在写入任何数据**之前**就把临时文件预分配到 effective_total_bytes
    // （见下方第 2 步 fallocate/SetFileInformationByHandle）。因此正常续传时
    // file_len 恒等于 effective_total_bytes，它**无法**反映“实际已写入内容量”，
    // 也就**无法**检测以下内容空洞类损坏：
    //   - 崩溃发生在 seek+write 与 update_segment_progress 之间（DB 记账领先磁盘）；
    //   - 外部工具截断了内容但保留了 apparent size；
    //   - 稀疏空洞被读为 0。
    // 这类内容损坏只能由末尾的 seg_total 聚合检查（run_coordinated_download 第 8 步）
    // 或可选的 checksum 兜底，size 检查对此形同虚设。
    //
    // 本检查能可靠捕获的，仅是**文件比上次预分配后更短**的情形：文件被外部删除
    // （file_len==0）或被截断到 effective_total_bytes 以下。一旦续传时（db_downloaded>0）
    // 文件存在，则上一会话必然已执行过预分配（预分配先于任何 worker 写入），
    // 故 file_len 本应 >= effective_total_bytes；若更短即为外部损坏，重置是安全的，
    // 且因合规续传文件恒 >= effective_total_bytes 而不会误伤。
    //
    // GrowOnWrite 布局不预分配，合规文件只保证覆盖已落库的最高写入位置
    // （durable 水位只在 fsync 覆盖后推进），判据随之换成该高水位。
    {
        let db_downloaded: i64 = segments.values().map(|s| s.downloaded_bytes).sum();
        let file_len = match replacement_len {
            Some(len) => len,
            None => match tokio::fs::metadata(dest).await {
                Ok(meta) => meta.len() as i64,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
                Err(error) => return Err(error.into()),
            },
        };
        let required_len = if file_layout.preallocates() {
            effective_total_bytes
        } else {
            written_high_water(&segments)
        };
        if spec.verifies_replacement()
            && (file_len < required_len || file_len > effective_total_bytes)
        {
            return Err(DownloadError::UnverifiedSource);
        }
        // 与 required_len 比较（而非更弱的 db_downloaded）：预分配后合规
        // 续传文件长度恒 >= effective_total_bytes，低于即为外部截断/删除。
        if db_downloaded > 0
            && (file_len == 0 || file_len < db_downloaded || file_len < required_len)
        {
            log_info!(
                "[coordinator] task {} file integrity mismatch: file_len={}, db_downloaded={}, expected>={}. Resetting.",
                task_id,
                file_len,
                db_downloaded,
                required_len
            );
            for seg in segments.values_mut() {
                seg.downloaded_bytes = 0;
                seg.state = SegState::Pending;
            }
            db.reset_segments_progress(task_id).await?;
        }
    }

    // 加速来源累计基数：必须在上面的进度复位之后读取（复位同时清零计数）。
    // `source_flushed` 是本次运行已落库的部分，`source_peak` 是本次运行的单调累计。
    // 节点池可能已被同一次下载的上一轮用过：它的累计已经落库，不能再算一次。
    let carried = if nodes.is_multi() {
        nodes.source_bytes(&multipath::in_flight(&nodes, &segments))
    } else {
        SourceBytes::default()
    };
    let source_base = match db.load_task_source_bytes(task_id).await {
        Ok(v) => v,
        Err(e) => {
            log_info!(
                "[coordinator] task {} load source bytes failed (counters restart from 0): {e:#}",
                task_id
            );
            SourceBytes::default()
        }
    }
    .saturating_sub(carried);
    let mut source_peak = carried;
    let mut source_flushed = carried;

    // ----- 2. Pre-allocate file to full size --------------------------------
    // 平台策略（fallocate / SetFileInformationByHandle / set_len 回退）见
    // preallocate_file_len——就地扩容（TrueSizeLarger）复用同一助手延长文件。
    // GrowOnWrite 布局跳过：文件随写入增长（见 file_layout 模块文档）。
    if !spec.verifies_replacement() {
        truncate_stale_tail(dest, effective_total_bytes as u64).await?;
        if file_layout.preallocates() {
            preallocate_file_len(dest, effective_total_bytes as u64, &temp_file_guard).await?;
        }
    }
    // Each verified replacement response must finish the exact requested
    // interval. Do not shrink a live interval under a worker.
    let split_window = if spec.verifies_replacement() {
        Some(0)
    } else {
        file_layout.split_window()
    };

    // ----- 3. Shared state for progress reporting ---------------------------
    let byte_counts = Arc::new(SegmentByteCounts::new(
        segments.values().map(|s| s.downloaded_bytes).sum(),
        spec.verifies_replacement(),
    ));
    // Segment restoration/coverage repair can move the real starting counter
    // in either direction relative to tasks.downloaded_bytes. Establish it
    // before spawning workers, through the same ordered progress channel.
    let baseline = byte_counts.retained() + scope.base;
    if progress_tx
        .send(ProgressUpdate {
            task_id: task_id.to_owned(),
            downloaded_bytes: baseline,
            download_baseline: Some(baseline),
            transfer_bytes: byte_counts.received(),
            staged_download: spec.verifies_replacement(),
            total_bytes: if scope.total_override > 0 {
                scope.total_override
            } else {
                effective_total_bytes
            },
            status: 1,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("segment progress receiver closed");
        return Err(DownloadError::Cancelled);
    }
    let generation_evidence = Arc::new(GenerationEvidence::default());
    let request_path = Arc::new(RequestPath::default());

    // 规划总大小的【共享可变】视图。worker 栈上的 i64 拷贝会在就地扩容后过期
    // （尾段 worker 拿旧值 → 对同一分母反复误报 TrueSizeLarger / 进度上报错误
    // 总量），故经 Arc<AtomicI64> 共享，仅由 coordinator 在扩容时单点更新。
    let planned_total = Arc::new(AtomicI64::new(effective_total_bytes));

    // hint 模式（无 probe 基线）的跨段版本一致性基线：第一个 206 响应携带的
    // (ETag, Last-Modified)。见 do_segment 内的 latch 守卫。
    let first_validators: Arc<StdMutex<Option<(String, String)>>> = Arc::new(StdMutex::new(None));

    // The shared segment-progress vector mirrors the `segments` map and is
    // updated by workers via std::sync::Mutex (cheap, no async).
    let seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>> =
        Arc::new(StdMutex::new(build_seg_state_vec(&segments)));

    // ----- 4. Event channel (workers → coordinator) -------------------------
    let (event_tx, mut event_rx) = mpsc::channel::<WorkerEvent>(64);

    // ----- 5. Worker pool ---------------------------------------------------
    // 渐进启动：`initial_segment_count` 是【最大连接数上限】，
    // 不是启动并发。启动只开 RAMP_INITIAL_WORKERS 条连接，后续由事件循环的
    // ramp 定时分支按吞吐反馈逐步扩容到 worker_cap。
    let pending_count = segments
        .values()
        .filter(|s| s.state == SegState::Pending)
        .count();

    // 本任务的连接数硬上限：规划段数 ∧ SEGMENT_HARD_CAP ∧ 域名学习缓存；
    // 无负面 cap 且允许 hint 解封时，可再抬到 hint×2（见 hint_uncap_ceiling）。
    let start_hint: Option<usize> = domain_conn_hint(url).map(|h| h as usize);
    // 可变：Auto 默认档下若扩容到顶仍有接近线性的增益，任务内解封翻倍
    // （见 in_task_uncap_ceiling）。
    let mut worker_cap = {
        let mut cap = initial_segment_count.clamp(1, SEGMENT_HARD_CAP) as usize;
        if let Some(domain_cap) = domain_conn_cap(url) {
            let dc = domain_cap.max(1) as usize;
            if dc < cap {
                log_info!(
                    "[adaptive] task {} 域名连接上限缓存命中：cap {} -> {}",
                    task_id,
                    cap,
                    dc
                );
                cap = dc;
            }
        }
        let before_uncap = cap;
        cap = hint_uncap_ceiling(
            allow_hint_uncap,
            domain_conn_cap(url),
            domain_conn_hint(url),
            cap,
        );
        if let Some(limit) = spec.connection_cap() {
            cap = cap.min(limit.max(1));
        }
        if cap > before_uncap {
            log_info!(
                "[adaptive] task {} hint 解封：cap {} -> {}（hint={:?}）",
                task_id,
                before_uncap,
                cap,
                domain_conn_hint(url)
            );
        }
        cap
    };
    // 高线程任务（超出自动探索上限）在默认软限制下几个任务就会撞 EMFILE。
    if worker_cap > HINT_UNCAP_MAX {
        crate::proc::raise_nofile_limit_once();
    }
    // 当前允许的活跃连接额度（ramp 控制变量，1..=worker_cap 内调整）。
    // 命中同域名正面起步提示时直接以已证明规模起步（消除重复爬坡）；
    // 首连接仍受下方 open-ended 单启动守卫约束，机队在首个 ramp tick 放出。
    let mut allowed_workers = initial_allowed_workers(worker_cap, domain_conn_hint(url));
    if allowed_workers > RAMP_INITIAL_WORKERS {
        log_info!(
            "[adaptive] task {} 正面起步提示命中：起步额度 {}（cap={}）",
            task_id,
            allowed_workers,
            worker_cap
        );
    }
    // 受益过的规模：起步额度作为下界；Improved 时抬到当时 allowed，
    // shrink/Collapse 回滚后 min 收敛。任务尾学习取 proven ∩ beneficial。
    let mut beneficial_scale: usize = allowed_workers;
    // 只为 Pending 段开 worker；resume 时多数段可能已完成。
    // 存在开放式首段候选（从字节 0 起的零进度 Pending 段，判据与下方
    // pending_assignments 的 open_ended 完全一致）时，初始只启动它一个：
    // 开放式首段是配额型端点（fnOS multiple-download 等）的潜在生命线，与
    // 其他 worker 并发启动会竞速消耗请求配额——竞速输掉 = 生命线永远 400 =
    // 任务死（实测随机复现）。其余 worker 由 ramp tick（RAMP_TICK_SECS=2s）
    // 自然补齐，正常服务器仅第二连接晚 2s，多段吞吐无感。
    let has_open_ended_candidate = !spec.verifies_replacement()
        && segments
            .values()
            .any(|s| s.state == SegState::Pending && s.start_byte + s.downloaded_bytes == 0);
    let initial_workers = if has_open_ended_candidate {
        pending_count.min(allowed_workers).min(1)
    } else {
        pending_count.min(allowed_workers)
    };
    // worker 周期 durable 进度汇聚表：各段仅在 fsync 覆盖推进时写入，
    // coordinator 每 DB_SAVE_INTERVAL_SECS 抽干后一次事务批量落库。
    let durable_progress: Arc<StdMutex<HashMap<i32, i64>>> =
        Arc::new(StdMutex::new(HashMap::new()));

    // fdatasync 合并闸：多段共享，把各 worker 每 3s 的整盘 fsync 合并为全局约每
    // MIN_SYNC_GAP 一次（fdatasync 本就刷整个 inode，per-fd 重复毫无意义）。
    let sync_gate = FileSyncGate::new();

    let mut worker_assign_txs: Vec<Option<mpsc::Sender<WorkerAssignment>>> =
        Vec::with_capacity(initial_workers);
    let mut worker_handles: Vec<Option<tokio::task::JoinHandle<()>>> =
        Vec::with_capacity(initial_workers);

    // Collect pending assignments.
    let mut pending_assignments: Vec<WorkerAssignment> = segments
        .values()
        .filter(|s| s.state == SegState::Pending)
        .map(|s| WorkerAssignment {
            seg_index: s.index,
            seg_start: s.start_byte,
            actual_start: s.start_byte + s.downloaded_bytes,
            seg_end: s.end_byte,
            // 从字节 0 起始的段用开放式 Range（fresh 下载恒有且仅有一个；
            // resume 时仅当该段零进度）。其余段闭区间。
            open_ended: !spec.verifies_replacement() && s.start_byte + s.downloaded_bytes == 0,
            // hint 模式（Range 未验证）的首连接完全不带 Range 头——配额型
            // 端点对 bounded Range 一律 400 且作废 token（fnOS 实测）。
            no_range: size_is_estimate && s.start_byte + s.downloaded_bytes == 0,
        })
        .collect();
    let mut assign_iter = pending_assignments.drain(..);

    // 协调器专属【子令牌】：所有 workers 监听它，而非任务主令牌 cancel_token。
    // 关键不变式——协调器遇致命错误（Path B）时只 cancel 这个子令牌来停掉 workers，
    // 【绝不】cancel 主令牌：run_download_inner 捕获 RangeNotSupported 后要用【存活的
    // 主令牌】回退 download_single 单流下载；若主令牌被 cancel，单流回退会瞬间命中
    // cancelled() 一个字节都下不了 → 任务永久卡死（历史致命 BUG）。用户主动取消时
    // cancel 主令牌，子令牌作为其 child 自动级联取消，workers 照常停止，语义不变。
    let worker_cancel = cancel_token.child_token();
    // Unwinding or dropping the coordinator must stop detached body readers as well.
    let _worker_cancel_on_drop = worker_cancel.clone().drop_guard();

    // 连接敏感 latch：workers 一旦观察到服务器对 Range 请求返回非 206（瞬时/持续 200），
    // 置位此标志。coordinator 据此停止【主动拆分】（见下方 proactive 定时分支）以降低
    // 连接 churn——每次拆分最终=一次新连接，激进预拆分会推高连接建立速率，从而诱发
    // alist 代理迅雷/光鸭云盘等连接受限后端的瞬时 200。按需的 reactive 拆分（空闲
    // worker 抢救尾段）仍保留，故不引入尾段停滞。仅在观察到敏感行为后生效——正常
    // 服务器永不置位，行为与优化前完全一致（零回归）。
    let conn_sensitive = Arc::new(AtomicBool::new(false));

    // 重连敌意 latch：吸收合并发生（配额型端点的强信号——新连接已被 400/403
    // 拒绝且 Pending 段已并入唯一存活流）时由 coordinator 置位。worker 据此把
    // 停滞容忍从 5s 提到 60s（见 CHUNK_STALL_TIMEOUT_HOSTILE）：此时掐流重连
    // 必然撞拒绝，等价于判死整个任务。
    let reconnect_hostile = Arc::new(AtomicBool::new(false));

    // Range 能力裁决（见 RANGE_VERDICT_* 常量）：hint 模式从 UNKNOWN 起步，
    // 首连接 plain GET 的响应决定裁决；probe/resume 路径恒 SUPPORTED。
    let range_verdict = Arc::new(AtomicU8::new(if size_is_estimate {
        RANGE_VERDICT_UNKNOWN
    } else {
        RANGE_VERDICT_SUPPORTED
    }));

    // ---- 多路径调度（ProxyMode::Auto 的备选路径在首个 worker 租借前挂入
    // 节点池，先验占优的路径起飞即被选中；非 Auto 任务只做窗口采样）----
    let mut multipath = multipath::Multipath::new(auto_proxy, multi_nic, url, &nodes, task_id);

    let marked = db.peer_segments(task_id).await?;
    let observer = peer_source.clone();
    let mut peers = peer::PeerLanes::new(
        peer::LaneCtx {
            task_id: task_id.to_string(),
            dest: dest.to_path_buf(),
            db: db.clone(),
            spawn_gen,
            seg_states: seg_states.clone(),
            byte_counts: byte_counts.clone(),
            speed_limiter: speed_limiter.clone(),
            sync_gate: sync_gate.clone(),
            cancel: worker_cancel.clone(),
            temp_file_guard: temp_file_guard.clone(),
        },
        // 替换校验逐段比对源站；写零文件系统上高偏移首写会填满整个间隙。
        peer_source.filter(|_| !spec.verifies_replacement() && file_layout.preallocates()),
        marked,
    );
    // 跳转链还不完整时为 `None`：资源是否公开无从判断，不得查询。
    let peer_query = |total: i64| {
        let route = request_path.route()?;
        // 途中换发的凭据或改写的地址同样说明文件不公开。
        if spec.current().carries_credentials() || spec.request_for(url).0 != url {
            return None;
        }
        let latched = first_validators
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default();
        let known = |given: &str, latched: String| {
            if given.is_empty() {
                latched
            } else {
                given.to_string()
            }
        };
        Some(crate::peer_source::PeerQuery {
            task_id: task_id.to_string(),
            url: url.to_string(),
            total_bytes: u64::try_from(total).unwrap_or(0),
            etag: known(etag, latched.0),
            last_modified: known(last_modified, latched.1),
            route,
        })
    };
    let notify_completed = |total: i64, peer_bytes: i64| {
        if let Some(observer) = &observer
            && let Some(query) = peer_query(total)
        {
            observer.completed(query, u64::try_from(peer_bytes).unwrap_or(0));
        }
    };
    // worker 生成上下文：启动与 ramp 扩容共用同一 spawn 路径。
    let ctx = WorkerSpawnCtx {
        event_tx,
        task_id: task_id.to_string(),
        url: url.to_string(),
        dest: dest.to_path_buf(),
        temp_file_guard: temp_file_guard.clone(),
        planned_total: planned_total.clone(),
        size_is_estimate,
        first_validators: first_validators.clone(),
        nodes: nodes.clone(),
        worker_cancel: worker_cancel.clone(),
        conn_sensitive: conn_sensitive.clone(),
        reconnect_hostile: reconnect_hostile.clone(),
        byte_counts: byte_counts.clone(),
        generation_evidence: generation_evidence.clone(),
        request_path: request_path.clone(),
        range_verdict: range_verdict.clone(),
        seg_states: seg_states.clone(),
        db: db.clone(),
        speed_limiter: speed_limiter.clone(),
        spec: spec.clone(),
        etag: etag.to_string(),
        last_modified: last_modified.to_string(),
        sync_gate: sync_gate.clone(),
        durable_progress: durable_progress.clone(),
        scope,
        spawn_gen,
    };

    // 开放式首段跟踪：当前仍由某 worker 持有开放式响应流的段索引；
    // 该段 Done/Failed 时清除（流已不在）。
    let mut open_ended_streaming: Option<i32> = None;

    for worker_id in 0..initial_workers {
        let (assign_tx, handle) = ctx.spawn(worker_id);

        // Send initial assignment (if available).
        if let Some(assignment) = assign_iter.next() {
            let seg_idx = assignment.seg_index;
            let is_open_ended = assignment.open_ended;
            if let Some(seg) = segments.get_mut(&seg_idx) {
                seg.state = SegState::Active;
            }
            // This send cannot fail — channel just created with capacity 4.
            if let Err(error) = assign_tx.try_send(assignment) {
                tracing::debug!(worker_id, %error, "initial HTTP worker assignment failed");
                if let Some(seg) = segments.get_mut(&seg_idx) {
                    seg.state = SegState::Pending;
                }
            }
            if is_open_ended {
                open_ended_streaming = Some(seg_idx);
            }
        }

        worker_assign_txs.push(Some(assign_tx));
        worker_handles.push(Some(handle));
    }
    drop(assign_iter);
    drop(pending_assignments);

    // If all segments are already completed (rare but possible), exit early.
    if all_done(&segments) {
        if spec.verifies_replacement() {
            let client = nodes.sys_client().ok_or(DownloadError::UnverifiedSource)?;
            spec.verify_completed_checkpoint(
                &client,
                db,
                task_id,
                url,
                effective_total_bytes,
                cancel_token,
            )
            .await?;
        }
        for tx in &mut worker_assign_txs {
            *tx = None;
        }
        let mut join_error = None;
        for handle in &mut worker_handles {
            if let Some(h) = handle.take()
                && let Err(error) = h.await
            {
                if error.is_cancelled() {
                    tracing::debug!("HTTP worker cancelled");
                } else if join_error.is_none() {
                    join_error = Some(error);
                } else {
                    crate::logger::report_warning(
                        "http-coordinator",
                        "join another completed worker",
                        &error,
                    );
                }
            }
        }
        if let Some(error) = join_error {
            return Err(DownloadError::Other(format!(
                "HTTP worker join failed: {error}"
            )));
        }
        let (_, mut runtime) = sampled_http_runtime(
            task_id,
            if scope.total_override > 0 {
                scope.total_override
            } else {
                effective_total_bytes
            },
            worker_cap as u32,
            &seg_states,
            scope,
            &generation_evidence.tracker,
        );
        runtime.source_bytes = sample_run_source_bytes(
            &nodes,
            &mut segments,
            &seg_states,
            byte_counts.peer_bytes(),
            source_base,
            &mut source_peak,
        );
        sink.emit(EngineEvent::TaskRuntimeChanged(runtime));
        if peers.unconfirmed()
            && request_path.route().is_none()
            && let Some(client) = nodes.sys_client()
        {
            let learn = request_path.learn_route(spec, &client, url, etag, effective_total_bytes);
            if cancel_token.run_until_cancelled(learn).await.is_none() {
                return Err(DownloadError::Cancelled);
            }
        }
        peers
            .settle(
                effective_total_bytes,
                source_base.peer + byte_counts.peer_bytes(),
                || peer_query(effective_total_bytes),
            )
            .await?;
        notify_completed(
            effective_total_bytes,
            source_base.peer + byte_counts.peer_bytes(),
        );
        return Ok(effective_total_bytes);
    }

    // ----- 6. Coordinator event loop ----------------------------------------
    // serial_mode: 当检测到服务器拒绝多连接（403/429）时置为 true，
    // 此后 coordinator 同一时刻只分配一个分段给一个 worker，
    // 避免并发连接触发服务器的反多线程机制。
    let mut serial_mode = false;
    let mut final_error: Option<DownloadError> = None;
    // 本次下载已执行的就地扩容次数（TrueSizeLarger 分支，上限 MAX_SIZE_EXPANSIONS）。
    let mut expansions: u32 = 0;

    // 吞吐量跟踪：用于动态调整 MIN_SPLIT_BYTES
    let mut last_throughput_bytes = byte_counts.throughput_count();
    let mut last_throughput_time = Instant::now();
    let mut current_min_split = MIN_SPLIT_BYTES;
    // 与 current_min_split 同节拍刷新的单连接速率估计，供拆分代价模型在逐段
    // 速率样本出现前使用（见 SplitCost::conn_bps）。
    let mut conn_bps_hint: Option<f64> = None;

    // Proactive split timer: pre-create Pending segments so the next idle
    // worker can pick one up immediately without a split in the hot path.
    let mut proactive_interval =
        tokio::time::interval(Duration::from_secs(PROACTIVE_SPLIT_INTERVAL_SECS));
    proactive_interval.tick().await; // consume the immediate first tick

    // ---- 渐进/自适应连接调度状态 ----
    // freeze：Active 可倍增扩容；Soft 冷却后 +1 试探；Hard 永久停扩。
    let mut freeze = FreezeState::Active;
    // 分级降级计数：第 1 次拒绝 → 乘性减半（保留存活连接）；第 2 次 → 串行模式。
    let mut reject_strikes: u32 = 0;
    // 单段瞬时失败隔离计数（seg_index → 已隔离次数），见 SEGMENT_TRANSIENT_REQUEUE_MAX。
    let mut transient_requeues: HashMap<i32, u32> = HashMap::new();
    // 首次拒绝乘性降额后的额度：此后仍高于它的在途连接被拒视为兑现那次降额
    // （shedding），而非新的拒绝证据。未降额过 = usize::MAX（永不 shedding）。
    let mut reject_quota: usize = usize::MAX;
    // 任务内解封前的连接天花板（None = 未解封或已回退）。解封后的超额连接被拒
    // 是越界证据而非连接压力：回退到它，不计拒绝、不写域名缓存，本任务不再解封。
    let mut uncap_floor: Option<usize> = None;
    let mut uncap_disabled = false;
    // 403 也可能是权限/签名错误，只有本次运行中的并发拒绝才允许退避续传。
    let mut confirmed_parallel_pressure = false;
    let mut revive_at: Option<Instant> = None;
    let mut revives_used: u32 = 0;
    // 无并发证据的 429 只在退避及首个已验证响应之前临时串行。
    let mut probing_after_429 = false;
    // 对端与 HTTP 共用下行：有对端流量的窗口里，HTTP 吞吐下跌不能归因于连接数。
    let mut ramp_last_peer = byte_counts.peer_bytes();
    let mut peer_in_last_window = false;
    // 上个 ramp tick 刚扩容，本 tick 用窗口吞吐评估扩容效果。
    let mut awaiting_ramp_eval = false;
    // 当前 awaiting 是否为软冻结 +1 试探窗（非倍增）。试探失败不写域名缓存。
    let mut probe_window = false;
    // 整任务累计软试探次数（受 RAMP_SOFT_PROBE_TASK_BUDGET 约束）。
    let mut soft_probe_task_used: u32 = 0;
    let mut pre_grow_throughput = 0.0_f64;
    // 扩容前的连接额度：评估判定崩塌/试探失败时回滚到此规模。
    let mut pre_grow_workers = allowed_workers;
    // 任务内观察到的峰值窗口吞吐（持续劣化收缩的参照基准）。
    let mut peak_throughput = 0.0_f64;
    // 持续劣化计数：连续 RAMP_SHRINK_STRIKES 个窗口跌破峰值 × RAMP_COLLAPSE_FACTOR
    // 时乘性收缩。吞吐恢复即清零。
    let mut shrink_strikes: u32 = 0;
    // 收缩验证：Some((收缩前额度, 收缩那一窗吞吐, 收缩后最高窗口吞吐, 已观察窗口数))。
    let mut shrink_eval: Option<(usize, f64, f64, u32)> = None;
    // 一次收缩被证伪（吞吐没有回升）后，本任务不再做持续劣化收缩。
    let mut shrink_disabled = false;
    // 正面学习：任务内【无拒绝窗口】观察到的最大存活连接数。任务无拒绝
    // 成功完成时作为同域名起步提示落盘（见函数末尾第 9 步）。
    let mut proven_scale: usize = 0;
    // ramp 独立采样窗口（与上方 min_split 采样解耦，互不污染窗口边界）。
    let mut ramp_last_bytes = byte_counts.throughput_count();
    let mut ramp_last_throttle_waits = speed_limiter.throttle_waits();
    let mut ramp_last_time = Instant::now();
    let mut ramp_interval = tokio::time::interval(Duration::from_secs(RAMP_TICK_SECS));
    // 最近一个节拍的判断：对端现在能不能领取分段。
    let mut peers_allowed = false;
    ramp_interval.tick().await; // consume the immediate first tick

    // UI 进度快照：coordinator 单点每 UI_REPORT_INTERVAL_MS 汇总 seg_states，
    // 取代各 worker 内 200ms 分散上报（字段语义与原 worker 发送一致）。
    let mut ui_interval =
        tokio::time::interval(Duration::from_millis(UI_REPORT_INTERVAL_MS as u64));
    ui_interval.tick().await; // consume the immediate first tick

    // 段进度批量落库：抽干 durable_progress，一次事务写入（与 worker 周期对齐）。
    let mut db_flush_interval = tokio::time::interval(Duration::from_secs(DB_SAVE_INTERVAL_SECS));
    db_flush_interval.tick().await; // consume the immediate first tick

    'coordinator: loop {
        tokio::select! {
            biased;

            _ = cancel_token.cancelled() => {
                for tx in &mut worker_assign_txs {
                    *tx = None;
                }
                final_error = Some(DownloadError::Cancelled);
                break;
            }

            event = event_rx.recv() => {
                match event {
                    Some(WorkerEvent::Retrying { seg_index, attempt, error }) => {
                        if let Err(e) = crate::task_activity::record(
                            db, sink, task_id, "retry",
                            format!("HTTP 分段 {seg_index} 第 {attempt} 次重试：{error}"), Some(1),
                        ).await {
                            tracing::error!(task_id, error = %e, "failed to persist HTTP segment retry");
                        }
                    }
                    Some(WorkerEvent::Done { worker_id, seg_index, downloaded_bytes }) => {
                        if open_ended_streaming == Some(seg_index) {
                            open_ended_streaming = None;
                        }
                        if probing_after_429
                            && range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED
                        {
                            probing_after_429 = false;
                            serial_mode = false;
                            ramp_interval.reset_immediately();
                        }
                        // Mark segment completed in our authoritative map.
                        // 合并竞态兜底：开放式首段被 merge 扩容的瞬间，worker 可能
                        // 已在【旧边界】break 并上报 Done——downloaded < size。直接
                        // 标 Completed 会把未下载的尾部当成已完成（静默空洞）。此时
                        // 把余量拆成新 Pending 段、本段收缩为已下区间后标记完成。
                        let mut shortfall_child: Option<i32> = None;
                        if let Some(seg) = segments.get_mut(&seg_index) {
                            if downloaded_bytes > 0 && downloaded_bytes < seg.size() {
                                let rem_start = seg.start_byte + downloaded_bytes;
                                let rem_end = seg.end_byte;
                                seg.end_byte = rem_start - 1;
                                seg.downloaded_bytes = downloaded_bytes;
                                seg.state = SegState::Completed;
                                let child_idx = next_index;
                                next_index += 1;
                                segments.insert(child_idx, LiveSegment {
                                    index: child_idx,
                                    start_byte: rem_start,
                                    end_byte: rem_end,
                                    downloaded_bytes: 0,
                                    state: SegState::Pending,
                                    rate_bps: None,
                                });
                                shortfall_child = Some(child_idx);
                            } else {
                                // Cap downloaded_bytes to segment size: a worker may
                                // have written one chunk past the split boundary before
                                // seg_states reflected the shrunk end_byte.  Clamping
                                // here keeps the coordinator's total accurate.
                                seg.downloaded_bytes = downloaded_bytes.min(seg.size());
                                seg.state = SegState::Completed;
                            }
                        }
                        if let Some(child_idx) = shortfall_child {
                            log_info!(
                                "[coordinator] task {} seg {} Done 短量（{} < 段大小），余量拆回 Pending 段 #{}",
                                task_id,
                                seg_index,
                                downloaded_bytes,
                                child_idx
                            );
                            if let Err(error) = persist_segment_change(
                                db, task_id, &segments, child_idx, Some(seg_index),
                            ).await {
                                worker_cancel.cancel();
                                for tx in &mut worker_assign_txs { *tx = None; }
                                final_error = Some(error);
                                break 'coordinator;
                            }
                            send_split_event(
                                sink, task_id, seg_index, child_idx, &segments, false, scope,
                            );
                            rebuild_seg_states(&segments, &seg_states);
                        }

                        // Sync the coordinator's view of active segments'
                        // downloaded_bytes from the shared state (updated by
                        // workers in real-time) so that split-point calculations
                        // use current data, not stale initial values.
                        sync_downloaded_from_shared(&mut segments, &seg_states);

                        // Try to assign new work to this worker.
                        // 串行模式下：同一时刻只允许一个 worker 工作，
                        // 且不进行分段拆分（避免产生新的并发连接）。
                        // 动态计算最小拆分阈值：根据最近的实时吞吐量调整，
                        // 低速时更积极拆分，高速时保守避免 HTTP 请求开销。
                        {
                            let now = Instant::now();
                            let elapsed = now.duration_since(last_throughput_time);
                            if elapsed.as_millis() >= 500 {
                                let current_bytes = byte_counts.throughput_count();
                                let delta = (current_bytes - last_throughput_bytes).max(0) as f64;
                                let throughput = delta / elapsed.as_secs_f64();
                                current_min_split = dynamic_min_split_bytes(throughput);
                                let transferring = segments
                                    .values()
                                    .filter(|s| s.state == SegState::Active)
                                    .count();
                                conn_bps_hint = (throughput > 0.0 && transferring > 0)
                                    .then_some(throughput / transferring as f64);
                                last_throughput_bytes = current_bytes;
                                last_throughput_time = now;
                            }
                        }

                        // Range 裁决未确认支持（探针并发在途）时，Done 不得
                        // 把 Pending 尾段以带 Range 的 assignment 派出去——
                        // 只允许从 0 起的零进度段保持 plain GET 语义，其余
                        // 退休本 worker 等裁决事件（支持 → ramp 补派；不支
                        // 持 → RangeVerdict 处理吸收或单流回退）。
                        let verdict_ok = range_verdict.load(Ordering::Relaxed)
                            == RANGE_VERDICT_SUPPORTED;
                        let next_work = if !verdict_ok {
                            match find_next_pending_only(&mut segments) {
                                Some(mut nw) if nw.assignment.actual_start == 0 => {
                                    nw.assignment.open_ended = true;
                                    nw.assignment.no_range = true;
                                    Some(nw)
                                }
                                Some(nw) => {
                                    if let Some(seg) =
                                        segments.get_mut(&nw.assignment.seg_index)
                                    {
                                        seg.state = SegState::Pending;
                                    }
                                    None
                                }
                                None => None,
                            }
                        } else if serial_mode {
                            let other_active =
                                segments.values().any(|s| s.state == SegState::Active);
                            if other_active {
                                // 还有其他 worker 在下载 → 退休当前 worker，等它完成
                                None
                            } else {
                                // 无其他活跃连接 → 取一个 Pending 分段（不拆分）
                                find_next_pending_only(&mut segments)
                            }
                        } else if worker_assign_txs.iter().filter(|tx| tx.is_some()).count()
                            > allowed_workers
                        {
                            // 乘性降级后的【自然退休】：存活 worker 数超出当前额度，
                            // 本 worker 完成当前段后不再领新活——绝不 cancel 进行中
                            // 的连接，已下载进度零丢弃。
                            None
                        } else {
                            find_next_work(
                                &mut segments,
                                &mut next_index,
                                effective_total_bytes,
                                current_min_split,
                                split_cost(&request_path, conn_bps_hint, split_window),
                            )
                        };

                        if let Some(next) = next_work {
                            let new_seg_idx = next.assignment.seg_index;
                            let redispatch_open = next.assignment.open_ended;

                            // Persist new/updated segments to DB.
                            if let Err(error) = persist_segment_change(
                                db, task_id, &segments,
                                new_seg_idx, next.split_parent,
                            ).await {
                                worker_cancel.cancel();
                                for tx in &mut worker_assign_txs { *tx = None; }
                                final_error = Some(error);
                                break 'coordinator;
                            }

                            // Notify host about the split event (if this came from a split).
                            if let Some(parent_idx) = next.split_parent {
                                send_split_event(
                                    sink, task_id, parent_idx, new_seg_idx,
                                    &segments, false, scope,
                                );
                            }

                            // Update shared visualization state (segment count
                            // or ranges may have changed due to split).
                            rebuild_seg_states(&segments, &seg_states);

                            if let Some(Some(tx)) = worker_assign_txs.get(worker_id) {
                                if tx.send(next.assignment).await.is_err() {
                                    // Worker died — reclaim segment.
                                    if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                        seg.state = SegState::Pending;
                                    }
                                } else if redispatch_open {
                                    // plain/开放式语义的段重新成为可吸收的生命线。
                                    open_ended_streaming = Some(new_seg_idx);
                                }
                            }
                        } else {
                            // No more work — retire this worker.
                            if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                *slot = None;
                            }
                        }

                        // Check if all segments are done.
                        if all_done(&segments) {
                            for tx in &mut worker_assign_txs {
                                *tx = None;
                            }
                            break;
                        }
                    }

                    Some(WorkerEvent::Failed { worker_id, seg_index, error }) => {
                        // worker 失败时已把共享进度退回真正落盘的位置。采样进度可能含
                        // 未落盘的字节，用它重派会在文件里留下空洞。
                        sync_downloaded_from_shared(&mut segments, &seg_states);
                        // 段失败即其响应流已断；若正是开放式首段则解除跟踪
                        //（重派 assignment 均为闭区间，不再具备开放式语义）。
                        if open_ended_streaming == Some(seg_index) {
                            open_ended_streaming = None;
                        }
                        // --- 就地扩容：服务器自报真实大小 > 当前规划 ----------
                        // （BUG-HTTP-HINT-UNDERSIZED）hint 偏小/文件在下载中增长。
                        // 处理方式是【就地扩容】而非清空重下：延长预分配 → 追加
                        // 尾段 [旧 total, 真实 total) → 更新共享 planned_total →
                        // 给仍存活的 worker 重新派工。已下数据全部保留（区间对齐、
                        // 版本一致由 do_segment 守卫），代价与文件体积无关。
                        //
                        // 并发重复报告：两个 worker 的 206 可能同时携带同一个更大
                        // 分母，第二个 Failed 到达时扩容已完成（reported <=
                        // effective）——按 stale 处理：不烧配额、不进致命分支，
                        // 仅把失败段回 Pending 并重新派工（worker 重试时会从共享
                        // planned_total 读到新值，不再误报）。
                        if let DownloadError::TrueSizeLarger(reported) = &error {
                            let reported_total = *reported;
                            if reported_total > effective_total_bytes {
                                if expansions >= MAX_SIZE_EXPANSIONS {
                                    // 配额耗尽：文件仍在增长/病态分母膨胀。显式
                                    // 失败（fail-loud），但【不清数据】——DB 段行
                                    // 与临时文件保留，重试时 resume 重新 probe。
                                    log_info!(
                                        "[coordinator] task {} 就地扩容已达上限 {}（服务器仍自报更大 \
                                         {} > {}），文件持续增长/分母异常，任务显式失败（数据保留可续）",
                                        task_id,
                                        MAX_SIZE_EXPANSIONS,
                                        reported_total,
                                        effective_total_bytes
                                    );
                                    worker_cancel.cancel();
                                    if let Some(seg) = segments.get_mut(&seg_index) {
                                        seg.state = SegState::Pending;
                                    }
                                    for tx in &mut worker_assign_txs {
                                        *tx = None;
                                    }
                                    final_error =
                                        Some(DownloadError::TrueSizeLarger(reported_total));
                                    break;
                                }
                                // 物理扩容临时文件（逻辑 EOF + 尽量物理分配）。
                                // 失败（如 ENOSPC）是致命错误：停 workers 上报。
                                // GrowOnWrite 布局不扩容：尾段写入时文件自然增长。
                                if file_layout.preallocates()
                                    && let Err(e) = preallocate_file_len(
                                        dest,
                                        reported_total as u64,
                                        &temp_file_guard,
                                    )
                                    .await
                                {
                                    log_info!(
                                        "[coordinator] task {} 就地扩容预分配失败: {}",
                                        task_id,
                                        e
                                    );
                                    worker_cancel.cancel();
                                    if let Some(seg) = segments.get_mut(&seg_index) {
                                        seg.state = SegState::Pending;
                                    }
                                    for tx in &mut worker_assign_txs {
                                        *tx = None;
                                    }
                                    final_error = Some(e);
                                    break;
                                }
                                expansions += 1;
                                let old_total = effective_total_bytes;
                                let tail_idx = next_index;
                                next_index += 1;
                                segments.insert(
                                    tail_idx,
                                    LiveSegment {
                                        index: tail_idx,
                                        start_byte: old_total,
                                        end_byte: reported_total - 1,
                                        downloaded_bytes: 0,
                                        state: SegState::Pending,
                                        rate_bps: None,
                                    },
                                );
                                effective_total_bytes = reported_total;
                                planned_total.store(reported_total, Ordering::Relaxed);
                                if let Err(error) = db.upsert_segment(task_id, tail_idx, old_total, reported_total - 1, 0).await {
                                    worker_cancel.cancel();
                                    for tx in &mut worker_assign_txs { *tx = None; }
                                    final_error = Some(error.into());
                                    break 'coordinator;
                                }
                                if scope.owns_task_total
                                    && let Err(error) = db
                                        .update_task_total_bytes(task_id, reported_total)
                                        .await {
                                        worker_cancel.cancel();
                                        for tx in &mut worker_assign_txs { *tx = None; }
                                        final_error = Some(error.into());
                                        break;
                                    }
                                rebuild_seg_states(&segments, &seg_states);
                                log_info!(
                                    "[coordinator] task {} 就地扩容（第 {}/{} 次）：规划 {} -> 服务器自报 \
                                     {}，追加尾段 #{} [{}, {}]，已下数据零丢弃",
                                    task_id,
                                    expansions,
                                    MAX_SIZE_EXPANSIONS,
                                    old_total,
                                    reported_total,
                                    tail_idx,
                                    old_total,
                                    reported_total - 1
                                );
                            } else {
                                log_info!(
                                    "[coordinator] task {} seg {} 滞后的 TrueSizeLarger（{} <= 已扩容 \
                                     {}），按 stale 重派",
                                    task_id,
                                    seg_index,
                                    reported_total,
                                    effective_total_bytes
                                );
                            }
                            // 失败段回 Pending，并给仍存活的 worker 重新派工
                            // （worker 对 TrueSizeLarger 保活等待新 assignment）。
                            if let Some(seg) = segments.get_mut(&seg_index) {
                                seg.state = SegState::Pending;
                            }
                            let verdict_ok = range_verdict.load(Ordering::Relaxed)
                                == RANGE_VERDICT_SUPPORTED;
                            let next_work = if !verdict_ok {
                                // Range 裁决未确认支持（hint 首枪 plain GET 抛出
                                // TrueSizeLarger 的路径）：绝不生成带 Range 的重派工
                                // ——配额型端点会被 bounded Range 作废 token。只允许
                                // 「从 0 起的零进度段」保持 plain GET 语义重飞；其余
                                // 段放回 Pending（该裁决下 ramp/proactive 均被门控，
                                // 若因此无工可派，存活性兜底会 fail-loud 保数据）。
                                match find_next_pending_only(&mut segments) {
                                    Some(mut nw) if nw.assignment.actual_start == 0 => {
                                        nw.assignment.open_ended = true;
                                        nw.assignment.no_range = true;
                                        Some(nw)
                                    }
                                    Some(nw) => {
                                        if let Some(seg) =
                                            segments.get_mut(&nw.assignment.seg_index)
                                        {
                                            seg.state = SegState::Pending;
                                        }
                                        None
                                    }
                                    None => None,
                                }
                            } else if serial_mode {
                                let other_active = segments.values()
                                    .any(|s| s.state == SegState::Active);
                                if other_active {
                                    None
                                } else {
                                    find_next_pending_only(&mut segments)
                                }
                            } else {
                                find_next_work(
                                    &mut segments,
                                    &mut next_index,
                                    effective_total_bytes,
                                    current_min_split,
                                    split_cost(&request_path, conn_bps_hint, split_window),
                                )
                            };
                            if let Some(mut next) = next_work {
                                let new_seg_idx = next.assignment.seg_index;
                                let redispatch_open = next.assignment.open_ended;
                                if let Err(error) = persist_segment_change(
                                    db, task_id, &segments,
                                    new_seg_idx, next.split_parent,
                                ).await {
                                    worker_cancel.cancel();
                                    for tx in &mut worker_assign_txs { *tx = None; }
                                    final_error = Some(error);
                                    break 'coordinator;
                                }
                                if let Some(parent_idx) = next.split_parent {
                                    send_split_event(
                                        sink, task_id, parent_idx, new_seg_idx,
                                        &segments, false, scope,
                                    );
                                }
                                rebuild_seg_states(&segments, &seg_states);
                                if redispatch_open {
                                    // plain/开放式语义的重飞段重新成为可吸收的
                                    // 生命线（初始派工同款跟踪）。
                                    open_ended_streaming = Some(new_seg_idx);
                                    // 尾段此刻才出现：只要裁决还不是「支持」（含探针在途），
                                    // 就在派工前补一次吸收，由这条流一直下到文件尾。探针迟到
                                    // 或不回时，尾段不能带 Range 派工，留着就没人下。之后判
                                    // 支持再照常拆分。派工后再吸收会晚于小文件写到旧段尾。
                                    if range_verdict.load(Ordering::Relaxed)
                                        != RANGE_VERDICT_SUPPORTED
                                    {
                                        absorb_pending_into_open_stream(
                                            db,
                                            task_id,
                                            &mut segments,
                                            &seg_states,
                                            open_ended_streaming,
                                            &reconnect_hostile,
                                        )
                                        .await;
                                        if let Some(seg) = segments.get(&new_seg_idx) {
                                            next.assignment.seg_end = seg.end_byte;
                                        }
                                    }
                                }
                                if let Some(Some(tx)) = worker_assign_txs.get(worker_id)
                                    && tx.send(next.assignment).await.is_err()
                                {
                                    if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                        seg.state = SegState::Pending;
                                    }
                                    if redispatch_open {
                                        open_ended_streaming = None;
                                    }
                                }
                            } else if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                *slot = None;
                            }
                            continue;
                        }
                        // --- 多 CDN 节点可归因失败：回收段重派 ----------------
                        // worker 已在钉定租约上把节点可归因错误翻译为
                        // CdnNodeFailed（SYS 租约错误不经翻译，不会到达此臂），
                        // 且 NodePool 已完成降权/踢除——此处只需把段回 Pending
                        // 并重新派工：下一次租借自然避开劣质节点。节点池全灭时
                        // 租约退 SYS，其错误走原语义分支——本臂绝不可能把任务
                        // 拖入无限循环。派工逻辑与 TrueSizeLarger 重派完全同款
                        //（verdict / 串行模式门控一致）。
                        if let DownloadError::CdnNodeFailed(msg) = &error {
                            log_info!(
                                "[coordinator] task {} seg {} CDN 节点失败，回收重派: {}",
                                task_id,
                                seg_index,
                                msg
                            );
                            if let Some(seg) = segments.get_mut(&seg_index) {
                                seg.state = SegState::Pending;
                            }
                            let verdict_ok = range_verdict.load(Ordering::Relaxed)
                                == RANGE_VERDICT_SUPPORTED;
                            let next_work = if !verdict_ok {
                                match find_next_pending_only(&mut segments) {
                                    Some(mut nw) if nw.assignment.actual_start == 0 => {
                                        nw.assignment.open_ended = true;
                                        nw.assignment.no_range = true;
                                        Some(nw)
                                    }
                                    Some(nw) => {
                                        if let Some(seg) =
                                            segments.get_mut(&nw.assignment.seg_index)
                                        {
                                            seg.state = SegState::Pending;
                                        }
                                        None
                                    }
                                    None => None,
                                }
                            } else if serial_mode {
                                let other_active = segments.values()
                                    .any(|s| s.state == SegState::Active);
                                if other_active {
                                    None
                                } else {
                                    find_next_pending_only(&mut segments)
                                }
                            } else {
                                find_next_work(
                                    &mut segments,
                                    &mut next_index,
                                    effective_total_bytes,
                                    current_min_split,
                                    split_cost(&request_path, conn_bps_hint, split_window),
                                )
                            };
                            if let Some(next) = next_work {
                                let new_seg_idx = next.assignment.seg_index;
                                let redispatch_open = next.assignment.open_ended;
                                if let Err(error) = persist_segment_change(
                                    db, task_id, &segments,
                                    new_seg_idx, next.split_parent,
                                ).await {
                                    worker_cancel.cancel();
                                    for tx in &mut worker_assign_txs { *tx = None; }
                                    final_error = Some(error);
                                    break 'coordinator;
                                }
                                if let Some(parent_idx) = next.split_parent {
                                    send_split_event(
                                        sink, task_id, parent_idx, new_seg_idx,
                                        &segments, false, scope,
                                    );
                                }
                                rebuild_seg_states(&segments, &seg_states);
                                if let Some(Some(tx)) = worker_assign_txs.get(worker_id) {
                                    if tx.send(next.assignment).await.is_err() {
                                        if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                            seg.state = SegState::Pending;
                                        }
                                    } else if redispatch_open {
                                        open_ended_streaming = Some(new_seg_idx);
                                    }
                                } else if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                    // worker 槽位已退休（竞态防御）：段回 Pending
                                    // 由存活 worker 的 Done 流程拾取。
                                    seg.state = SegState::Pending;
                                }
                            } else if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                // 无工可派（串行模式他段在跑等）：退休本 worker，
                                // Pending 段由存活 worker 拾取（与既有重派同款）。
                                *slot = None;
                            }
                            continue;
                        }

                        // --- 单段瞬时失败隔离 ------------------------------------
                        // 段内重试预算耗尽的瞬时错误（断流 / 停滞 / 连接重置 / 5xx，
                        // 判据与任务级自动重试同源）而其它已验证响应仍在传 body：
                        // 是这一条连接 / 这一跳链路坏了，不是服务器不可用。把段放回
                        // Pending、退休本 worker（下个 ramp tick 按额度补一个新连接），
                        // 其余连接照常下载。旧逻辑直接整任务失败，再由管理器自动重试
                        // 从 4 条连接重新爬坡——代理链路抖动时速度呈锯齿。每段最多
                        // 隔离 SEGMENT_TRANSIENT_REQUEUE_MAX 次，超出仍按原语义上抛。
                        if !serial_mode
                            && !reconnect_hostile.load(Ordering::Relaxed)
                            && range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED
                            && !is_server_rejection(&error)
                            && !is_http_400(&error)
                            && generation_evidence.has_active_response()
                            // 本地 I/O / DB 失败走的是不做检查点的 `?` 出口：共享进度可能
                            // 领先于真正落入文件的字节（BufWriter 未刷即丢弃），按共享进度
                            // 重派会留下空洞。这类错误也不是链路问题，交原语义处置。
                            && !matches!(error, DownloadError::Io(_) | DownloadError::Db(_))
                            && crate::net_failure::is_retriable_error(
                                &crate::error::download_error_chain_text(&error),
                            )
                        {
                            let used = transient_requeues.entry(seg_index).or_insert(0);
                            if *used < SEGMENT_TRANSIENT_REQUEUE_MAX {
                                *used += 1;
                                log_info!(
                                    "[coordinator] task {} seg {} 瞬时失败隔离（第 {}/{} 次）：\
                                     其它连接仍在传输，段回队列由新连接接手：{}",
                                    task_id,
                                    seg_index,
                                    *used,
                                    SEGMENT_TRANSIENT_REQUEUE_MAX,
                                    error
                                );
                                sync_downloaded_from_shared(&mut segments, &seg_states);
                                if let Some(seg) = segments.get_mut(&seg_index) {
                                    seg.rate_bps = None;
                                    seg.state = if seg.remaining() == 0 {
                                        SegState::Completed
                                    } else {
                                        SegState::Pending
                                    };
                                }
                                if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                    *slot = None;
                                }
                                if all_done(&segments) {
                                    for tx in &mut worker_assign_txs {
                                        *tx = None;
                                    }
                                    break;
                                }
                                continue;
                            }
                        }

                        // 失败处置分三类：
                        //   (1) 403/429/400 拒绝，且本 generation 还有其它请求在途；
                        //   (2) 任务已有可保留 Range 进度后偶发 200 全量响应；
                        //   (3) 当前 URL 全部拒绝、真·无 Range 或其它致命错误。
                        // (1)(2) 走串行降级：保数据、退休失败 worker、保活其它 worker；
                        // (3) 走 Path B：仅停 workers 并上报错误。
                        let is_range_err =
                            matches!(error, DownloadError::RangeNotSupported(_));
                        // 是否存在任何可保留进度；这里允许历史进度参与，只用于决定
                        // 重试/清盘，不用于学习跨任务域名连接上限。
                        let any_data = byte_counts.origin_bytes() > 0;
                        // Active 只代表当前 generation 请求仍在途；Completed 是历史
                        // 状态，绝不能作为“当前还有其它连接”的证据。
                        let other_in_flight = has_other_in_flight(&segments, seg_index);

                        // Range 曾工作过却收到 RangeNotSupported，可按瞬时 200 处理以
                        // 保留进度；是否写域名 cap 仍由存活的已验证响应单独门控。
                        let transient_range = is_range_err && any_data;
                        let server_rejection = is_server_rejection(&error);
                        // 400 可参与当前任务降级，但语义宽泛，永不写域名连接缓存。
                        let conn_rejection = server_rejection || is_http_400(&error);
                        if server_rejection && other_in_flight {
                            confirmed_parallel_pressure |= generation_evidence.has_active_response();
                        }
                        // 429 是明确的限流信号，首个分段尚未写入时也可退避。403
                        // 仅在本次运行曾出现并发拒绝时试单连接；历史进度不是证据。
                        let rate_limited = is_http_429(&error);
                        let may_recover = rate_limited || (server_rejection && confirmed_parallel_pressure);
                        if may_recover && !other_in_flight
                            && range_verdict.load(Ordering::Relaxed) != RANGE_VERDICT_UNSUPPORTED
                            && revives_used < ALL_REJECTED_REVIVE_MAX
                        {
                            revives_used += 1;
                            let delay = ALL_REJECTED_REVIVE_BASE_DELAY * revives_used;
                            probing_after_429 |= rate_limited && !serial_mode && !confirmed_parallel_pressure;
                            serial_mode = true;
                            if !probing_after_429 {
                                worker_cap = 1;
                                allowed_workers = 1;
                                freeze = FreezeState::Hard;
                            }
                            awaiting_ramp_eval = false;
                            probe_window = false;
                            if let Some(seg) = segments.get_mut(&seg_index) {
                                seg.rate_bps = None;
                                seg.state = SegState::Pending;
                            }
                            if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                *slot = None;
                            }
                            revive_at = Some(Instant::now() + delay);
                            log_info!(
                                "[coordinator] task {} seg {} 被服务器拒绝（{error}），{:?} 后降为单连接续传（{}/{}）",
                                task_id,
                                seg_index,
                                delay,
                                revives_used,
                                ALL_REJECTED_REVIVE_MAX
                            );
                            continue;
                        }
                        if (conn_rejection && other_in_flight) || transient_range {
                            // ---- 分级自适应降级 ----
                            // 第 1 次拒绝且存活连接充足：乘性减半连接额度，冻结扩容，
                            // 保留所有存活连接（超额部分完成当前段后自然退休）；
                            // 再次拒绝（或本就只有 <=2 条连接）才降到串行模式。
                            let alive = worker_assign_txs
                                .iter()
                                .filter(|tx| tx.is_some())
                                .count();
                            // 降额后仍在途的超额连接（同一扩容批次一起被拒的请求）
                            // 被拒，只是在兑现上一次降额，不是「降额后仍被拒」的新
                            // 证据：只退休本 worker，不再升级为串行 / 单连接缓存。
                            // 实测 Hetzner 每 IP 限 5 连接：4→8 扩容的 4 条新连接
                            // 几乎同时 429，旧逻辑第 2 条就把任务打成串行并写入
                            // 24h 单连接缓存，速度从 4 连接跌到 1 连接。
                            // reject_quota 只在降额 / 解封回退后才小于 usize::MAX。
                            let shedding_excess =
                                !transient_range && !serial_mode && alive > reject_quota;
                            // 解封越过 advisor 天花板后的首个拒绝：越界的是本任务自己
                            // 加出来的连接（实测 USTC 16 条正常、16→32 后 429），回退到
                            // 解封前的天花板，不算拒绝、不学习域名上限。
                            let overshoot_floor = uncap_floor.filter(|&floor| {
                                !shedding_excess && !transient_range && !serial_mode && alive > floor
                            });
                            if !shedding_excess && overshoot_floor.is_none() {
                                reject_strikes += 1;
                            }
                            freeze = FreezeState::Hard;
                            awaiting_ramp_eval = false;
                            probe_window = false;
                            let reason = if transient_range {
                                "transient-200"
                            } else {
                                "server-rejection"
                            };
                            if let Some(floor) = overshoot_floor {
                                worker_cap = floor;
                                allowed_workers = floor;
                                reject_quota = floor;
                                uncap_floor = None;
                                uncap_disabled = true;
                                log_info!(
                                    "[adaptive] task {} seg {} 解封越界被拒：{} alive -> 回退到解封前上限 {}",
                                    task_id,
                                    seg_index,
                                    alive,
                                    floor
                                );
                            } else if shedding_excess {
                                log_info!(
                                    "[adaptive] task {} seg {} rejected while shedding excess \
                                     connections ({} alive > {} allowed); retiring worker only",
                                    task_id,
                                    seg_index,
                                    alive,
                                    allowed_workers
                                );
                            } else if !serial_mode && reject_strikes == 1 && alive > 2 {
                                allowed_workers = (alive / 2).max(1);
                                if server_rejection {
                                    worker_cap = allowed_workers;
                                }
                                reject_quota = allowed_workers;
                                log_info!(
                                    "[adaptive] task {} ramp down: {} -> {}, reason={}, \
                                     preserve_active=true",
                                    task_id,
                                    alive,
                                    allowed_workers,
                                    reason
                                );
                                // 仅当拒绝发生时有另一个【已验证响应】仍在传 body，
                                // 才能证明是连接压力而非签名 URL 整体失效。
                                if generation_evidence.can_learn_conn_cap(server_rejection) {
                                    record_domain_conn_cap_persist(
                                        url,
                                        allowed_workers as i32,
                                        db,
                                    );
                                }
                            } else if !serial_mode {
                                // ---- 降级为串行模式 ----
                                log_info!(
                                    "[coordinator] task {} seg {} 降级为串行模式 (reason={})",
                                    task_id,
                                    seg_index,
                                    reason
                                );
                                serial_mode = true;
                                worker_cap = 1;
                                allowed_workers = 1;
                                // 同上：只凭历史 Completed 段或其它尚未收到响应的
                                // Active 请求，不能把整个域名投毒成 24h 单连接。
                                if generation_evidence.can_learn_conn_cap(server_rejection) {
                                    record_single_conn_domain_persist(url, db);
                                }
                            }

                            // 将失败分段标记为 Pending，等待串行下载
                            if let Some(seg) = segments.get_mut(&seg_index) {
                                seg.state = SegState::Pending;
                            }

                            // ---- 开放式首段吸收（连接配额自救）----
                            // 服务器拒绝新连接，但开放式首段的响应流仍活着：把
                            // 右侧【字节连续且零进度】的 Pending 段全部并入该段，
                            // 复用这条已建立的流下完整个文件，无需任何新请求。
                            // 这是配额型端点（fnOS multiple-download）唯一能下完
                            // 的方式。见 absorb_pending_into_open_stream。
                            absorb_pending_into_open_stream(
                                db,
                                task_id,
                                &mut segments,
                                &seg_states,
                                open_ended_streaming,
                                &reconnect_hostile,
                            )
                            .await;

                            // 退休当前失败的 worker（关闭其分配通道）
                            if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                *slot = None;
                            }

                            // 无存活 worker 时，无进度或浅进度的 Range 拒绝仍可清盘回退。
                            // 深断点上的 403/429/400 可能是配额、并发或请求限制；
                            // 清盘不会解除限制，只会丢掉可续传的数据。
                            // 只有 200 明确表示服务器忽略 Range，才另存一份普通 GET，
                            // 在校验并保存成功前不碰原断点。
                            let any_alive = worker_assign_txs.iter().any(|tx| tx.is_some())
                                || segments.values().any(|s| s.state == SegState::Active);
                            if !any_alive && !all_done(&segments) {
                                let downloaded = byte_counts.origin_bytes();
                                let range_family =
                                    matches!(error, DownloadError::RangeNotSupported(_));
                                let discard_ok = downloaded < RANGE_FAMILY_DISCARD_MAX;
                                let ignored_range = matches!(
                                    &error,
                                    DownloadError::RangeNotSupported(RangeRejection::Http(
                                        reqwest::StatusCode::OK
                                    ))
                                );
                                final_error = Some(if !any_data || (range_family && discard_ok) {
                                    DownloadError::RangeNotSupported(RangeRejection::Other(
                                        format!("every connection rejected ({error})"),
                                    ))
                                } else if ignored_range {
                                    DownloadError::RangeResumeRejected {
                                        total_bytes: effective_total_bytes,
                                    }
                                } else {
                                    DownloadError::Other(format!(
                                        "服务器拒绝所有下载连接（包括单连接），无法继续下载：{error}"
                                    ))
                                });
                                break;
                            }

                            // 不 break、不 cancel — 让已建立连接的 active workers
                            // 继续下载。当它们完成后，Done 事件会触发串行分配剩余
                            // Pending 分段。
                        } else {
                            // Path B：真·无 Range 或其它致命错误。
                            // 只 cancel【子令牌】停 workers，【绝不】cancel 主令牌——
                            // run_download_inner 捕获 RangeNotSupported 后要用【存活的
                            // 主令牌】回退 download_single 单流；cancel 主令牌会让回退
                            // 瞬间命中 cancelled() 一个字节都下不了 → 任务永久卡死
                            // （历史致命 BUG）。真·无 Range 时 do_segment 已按
                            // any_data==0 记录主机单连接缓存，此处无需再记。
                            worker_cancel.cancel();
                            if let Some(seg) = segments.get_mut(&seg_index) {
                                seg.state = SegState::Pending;
                            }
                            for tx in &mut worker_assign_txs {
                                *tx = None;
                            }
                            if final_error.is_none() {
                                // 已验证 Range 请求持续被限流时保留零进度裸 GET 回退；
                                // 未验证的裸 GET 已经耗尽退避，不再发同一个请求。
                                let tried_range =
                                    range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED;
                                final_error = Some(if conn_rejection
                                    && !any_data
                                    && (!may_recover || (rate_limited && tried_range))
                                {
                                    DownloadError::RangeNotSupported(RangeRejection::Other(
                                        format!("every connection rejected, no byte ever served: {error}"),
                                    ))
                                } else {
                                    error
                                });
                            }
                            break;
                        }
                    }

                    Some(WorkerEvent::Preempted { worker_id, seg_index }) => {
                        // 完成时间抢占：worker 已在取消分支刷盘并把进度写入共享
                        // seg_states。剩余字节回 Pending，本 worker 立即领新活——
                        // 新租借按最新路径估计落到最优路径（通常正是剩余字节）。
                        sync_downloaded_from_shared(&mut segments, &seg_states);
                        if let Some(seg) = segments.get_mut(&seg_index) {
                            seg.rate_bps = None;
                            seg.state = if seg.remaining() == 0 {
                                SegState::Completed
                            } else {
                                SegState::Pending
                            };
                        }
                        if all_done(&segments) {
                            for tx in &mut worker_assign_txs {
                                *tx = None;
                            }
                            break;
                        }
                        let next_work = if serial_mode {
                            let other_active =
                                segments.values().any(|s| s.state == SegState::Active);
                            if other_active {
                                None
                            } else {
                                find_next_pending_only(&mut segments)
                            }
                        } else if reject_strikes > 0
                            && worker_assign_txs.iter().filter(|tx| tx.is_some()).count()
                                > allowed_workers
                        {
                            // 拒绝降级后的额度收缩期：本 worker 顺势退休。抢占本身
                            // 是交接不是扩容，其余情况（含探索 worker 暂超额度）
                            // 一律续派，避免余量等待下一个 Done。
                            None
                        } else {
                            find_next_work(
                                &mut segments,
                                &mut next_index,
                                effective_total_bytes,
                                current_min_split,
                                split_cost(&request_path, conn_bps_hint, split_window),
                            )
                        };
                        if let Some(next) = next_work {
                            let new_seg_idx = next.assignment.seg_index;
                            if let Err(error) = persist_segment_change(
                                db, task_id, &segments,
                                new_seg_idx, next.split_parent,
                            ).await {
                                worker_cancel.cancel();
                                for tx in &mut worker_assign_txs { *tx = None; }
                                final_error = Some(error);
                                break 'coordinator;
                            }
                            if let Some(parent_idx) = next.split_parent {
                                send_split_event(
                                    sink, task_id, parent_idx, new_seg_idx,
                                    &segments, false, scope,
                                );
                            }
                            rebuild_seg_states(&segments, &seg_states);
                            if let Some(Some(tx)) = worker_assign_txs.get(worker_id)
                                && tx.send(next.assignment).await.is_err()
                                && let Some(seg) = segments.get_mut(&new_seg_idx)
                            {
                                seg.state = SegState::Pending;
                            }
                        } else if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                            // 无工可派/额度收缩期：退休本 worker，Pending 余量由存活
                            // worker 拾取。
                            *slot = None;
                        }
                    }

                    Some(WorkerEvent::RangeVerdict { supports_range }) => {
                        if supports_range {
                            // 首响应证实 Range 支持（206 或 Accept-Ranges: bytes）：
                            // ramp 裁决门放行，后续 tick 照常扩容多段；持久化标记，
                            // 此后 resume 走正常 probe 路径（写失败仅降级：resume
                            // 会再走一次保守启动，多花一次裁决，无正确性影响）。
                            if let Err(error) = db.set_task_range_verified(task_id, true).await {
                                crate::logger::report_warning("http-coordinator", "persist Range capability", &error);
                            }
                            log_info!(
                                "[coordinator] task {} hint 首响应确认 Range 支持，放行多段扩容",
                                task_id
                            );
                            // 探测期间首段流被当作唯一生命线；判支持后解除，并立即扩容。
                            if reconnect_hostile.swap(false, Ordering::Relaxed) {
                                ramp_interval.reset_immediately();
                            }
                        } else {
                            // 首响应无 Range 能力证据：本任务判定为 Range 敌对/
                            // 未知（配额型端点对 bounded Range 一律 400 且作废
                            // token）。hint 任务规划期只建了一个覆盖全文件的段，
                            // 这条 plain GET 流就是唯一生命线：冻结扩容、抑制
                            // 主动拆分、提高停滞容忍（掐流重连必被拒）。吸收
                            // 调用兜底 resume 等存在多段的边角（通常为 no-op）。
                            log_info!(
                                "[coordinator] task {} hint 首响应无 Range 支持证据，\
                                 保持首段 plain GET 单流下完",
                                task_id
                            );
                            freeze = FreezeState::Hard;
                            conn_sensitive.store(true, Ordering::Relaxed);
                            reconnect_hostile.store(true, Ordering::Relaxed);
                            absorb_pending_into_open_stream(
                                db,
                                task_id,
                                &mut segments,
                                &seg_states,
                                open_ended_streaming,
                                &reconnect_hostile,
                            )
                            .await;
                            // 探针裁决迟到于首段完成（并发探针 + hint 偏小
                            // 扩容出的尾段）：已无活流可吸收、尾段又不能带
                            // Range 派工——归一 RangeNotSupported 交
                            // run_download_inner 单流 plain GET 回退（只停
                            // worker 子令牌，主令牌保持存活）。
                            let has_pending = segments
                                .values()
                                .any(|seg| seg.state == SegState::Pending);
                            let has_active = segments
                                .values()
                                .any(|seg| seg.state == SegState::Active);
                            if has_pending && !has_active && !all_done(&segments) {
                                worker_cancel.cancel();
                                for tx in &mut worker_assign_txs {
                                    *tx = None;
                                }
                                final_error = Some(DownloadError::RangeNotSupported(
                                    RangeRejection::Other(
                                        "hint range probe rejected after first segment finished; falling back to single stream"
                                            .to_owned(),
                                    ),
                                ));
                                break 'coordinator;
                            }
                        }
                    }

                    Some(WorkerEvent::OpenEndedEstablished) => {
                        // open-ended 首响应已通过校验：立即触发一次 ramp pass
                        // 放出机队，不必干等下一个 2s tick。
                        ramp_interval.reset_immediately();
                    }

                    None => {
                        // All workers dropped their event_tx — we're done.
                        break;
                    }
                }
            }

            // --- Proactive split timer ------------------------------------
            // Periodically pre-split the largest active segment to create a
            // Pending segment.  The next worker to finish picks it up via
            // find_next_work → Strategy 1 (Pending), skipping the expensive
            // split + DB-persist that would otherwise block the Done handler.
            _ = proactive_interval.tick() => {
                // conn_sensitive：一旦观察到服务器对 Range 返回非 206（见 do_segment 置位处），
                // 停止【主动拆分】以降低连接 churn（reactive 拆分仍保留做尾段抢救）。
                // range_verdict：hint 任务在首响应裁决前/裁决为不支持时，绝不拆分——
                // 拆分会临时缩小首段共享预算，在「响应头已到、UNSUPPORTED 事件仍在
                // 途中」的窗口里可能让首段 plain GET 流被旧预算提前截断。
                if !serial_mode
                    && !conn_sensitive.load(Ordering::Relaxed)
                    && range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED
                    && !all_done(&segments)
                {
                    sync_downloaded_from_shared(&mut segments, &seg_states);
                    // Try proactive split at the normal threshold first; if that fails
                    // (last segment has < current_min_split but >= TAIL_MIN_SPLIT_BYTES
                    // remaining), also try the tail micro threshold so the proactive
                    // timer covers the full range from current_min_split down to 64 KB.
                    let work = try_proactive_split(
                        &mut segments,
                        &mut next_index,
                        current_min_split,
                        split_cost(&request_path, conn_bps_hint, split_window),
                    )
                    .or_else(|| {
                        if current_min_split > TAIL_MIN_SPLIT_BYTES {
                            // Mirror the straggler guard from find_next_work Strategy 3:
                            // only pre-create a pending micro-segment when there is a
                            // genuine outlier (largest active segment ≥ 2 × TAIL_MIN_SPLIT_BYTES).
                            // Pre-splitting equally-small segments would prime idle workers
                            // to cascade-split the tail and retire en-masse at 99%.
                            let max_remaining = segments
                                .values()
                                .filter(|s| s.state == SegState::Active)
                                .map(|s| s.remaining())
                                .max()
                                .unwrap_or(0);
                            if max_remaining >= 2 * TAIL_MIN_SPLIT_BYTES {
                                try_proactive_split(
                                    &mut segments,
                                    &mut next_index,
                                    TAIL_MIN_SPLIT_BYTES,
                                    split_cost(&request_path, conn_bps_hint, split_window),
                                )
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    });
                    if let Some(next) = work {
                        let new_seg_idx = next.assignment.seg_index;
                        if let Err(error) = persist_segment_change(
                            db, task_id, &segments,
                            new_seg_idx, next.split_parent,
                        ).await {
                            worker_cancel.cancel();
                            for tx in &mut worker_assign_txs { *tx = None; }
                            final_error = Some(error);
                            break 'coordinator;
                        }
                        if let Some(parent_idx) = next.split_parent {
                            send_split_event(
                                sink, task_id, parent_idx, new_seg_idx,
                                &segments, true, scope,
                            );
                        }
                        rebuild_seg_states(&segments, &seg_states);
                    }
                }
            }

            // --- Adaptive ramp timer -------------------------------------
            // 渐进启动 + 自适应扩容：每个窗口测一次总吞吐；上次扩容有净收益且
            // 无拒绝/连接敏感信号时倍增连接额度，否则软/硬冻结；随后按额度
            // 补充 worker（优先领 Pending 段，否则拆分最大 Active 段）。
            _ = ramp_interval.tick() => {
                let now = Instant::now();

                // 槽位对账：worker task 可能未经事件通道即消亡（panic 展开、
                // Done 派工时 send 失败但槽位仍为 Some 的历史缝隙）。以
                // JoinHandle::is_finished 为准清掉死槽位，否则 alive 永远
                // 高估，下方存活性兜底永不触发，任务会无错误地永久停滞。
                for (tx, h) in worker_assign_txs.iter_mut().zip(worker_handles.iter()) {
                    if tx.is_some() && h.as_ref().is_none_or(|h| h.is_finished()) {
                        *tx = None;
                    }
                }
                let mut alive = worker_assign_txs.iter().filter(|t| t.is_some()).count();
                if probing_after_429 && revive_at.is_none()
                    && generation_evidence.has_active_response()
                    && range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED
                {
                    probing_after_429 = false;
                    serial_mode = false;
                }

                // 退避到点且无在途连接，只派一个 worker 从已有分段的偏移续传。
                if let Some(at) = revive_at
                    && now >= at
                {
                    revive_at = None;
                    sync_downloaded_from_shared(&mut segments, &seg_states);
                    if alive == 0
                        && let Some(mut next) = find_next_pending_only(&mut segments)
                    {
                        let new_seg_idx = next.assignment.seg_index;
                        // 还未裁决 Range 能力的首枪限流：重试同样的 plain GET，
                        // 不能在未验证的端点上改发有界 Range。
                        let plain_start = next.assignment.actual_start == 0
                            && matches!(
                                range_verdict.load(Ordering::Relaxed),
                                RANGE_VERDICT_UNKNOWN | RANGE_VERDICT_PROBING
                            );
                        if plain_start {
                            next.assignment.no_range = true;
                            next.assignment.open_ended = true;
                        }
                        rebuild_seg_states(&segments, &seg_states);
                        let worker_id = worker_assign_txs.len();
                        let (assign_tx, handle) = ctx.spawn(worker_id);
                        if assign_tx.try_send(next.assignment).is_err() {
                            if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                seg.state = SegState::Pending;
                            }
                        } else {
                            worker_assign_txs.push(Some(assign_tx));
                            worker_handles.push(Some(handle));
                            if plain_start {
                                open_ended_streaming = Some(new_seg_idx);
                            }
                            alive += 1;
                            log_info!(
                                "[coordinator] task {} 单连接复活：seg {}",
                                task_id,
                                new_seg_idx
                            );
                        }
                    }
                }

                // 短窗口守卫（open-ended 即时放队后常见）：只做对账 + 按当前
                // 额度补队，跳过吞吐采样/评估/shrink/扩容，且不推进 ramp_last_*
                // ——保证下个整窗测速干净。awaiting 顺延到下个整窗消费。
                let dt_ms = now.duration_since(ramp_last_time).as_millis();
                if dt_ms < RAMP_MIN_EVAL_WINDOW_MS {
                    let range_ok =
                        range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED;
                    if !serial_mode && !all_done(&segments) && range_ok {
                        while alive < allowed_workers {
                            sync_downloaded_from_shared(&mut segments, &seg_states);
                            let Some(next) = find_next_work(
                                &mut segments,
                                &mut next_index,
                                effective_total_bytes,
                                current_min_split,
                                split_cost(&request_path, conn_bps_hint, split_window),
                            ) else {
                                break;
                            };
                            let new_seg_idx = next.assignment.seg_index;
                            if let Err(error) = persist_segment_change(
                                db, task_id, &segments,
                                new_seg_idx, next.split_parent,
                            ).await {
                                worker_cancel.cancel();
                                for tx in &mut worker_assign_txs { *tx = None; }
                                final_error = Some(error);
                                break 'coordinator;
                            }
                            if let Some(parent_idx) = next.split_parent {
                                send_split_event(
                                    sink, task_id, parent_idx, new_seg_idx,
                                    &segments, false, scope,
                                );
                            }
                            rebuild_seg_states(&segments, &seg_states);
                            let worker_id = worker_assign_txs.len();
                            let (assign_tx, handle) = ctx.spawn(worker_id);
                            if assign_tx.try_send(next.assignment).is_err() {
                                if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                    seg.state = SegState::Pending;
                                }
                                break;
                            }
                            worker_assign_txs.push(Some(assign_tx));
                            worker_handles.push(Some(handle));
                            alive += 1;
                        }
                    }
                    if alive == 0 && !peers.busy() && revive_at.is_none() && !all_done(&segments) {
                        log_info!(
                            "[coordinator] task {} 所有 worker 已退出但任务未完成，退出事件循环",
                            task_id
                        );
                        break;
                    }
                    continue;
                }

                // 1. 测量本窗口总吞吐（独立采样窗口，与 min_split 采样解耦）。
                let elapsed = now.duration_since(ramp_last_time).as_secs_f64();
                let bytes = byte_counts.displayed();
                let sampled_bytes = byte_counts.throughput_count();
                let throughput = if elapsed > 0.0 {
                    (sampled_bytes - ramp_last_bytes).max(0) as f64 / elapsed
                } else {
                    0.0
                };
                ramp_last_bytes = sampled_bytes;
                let peer_bytes = byte_counts.peer_bytes();
                let peer_delta = peer_bytes - ramp_last_peer;
                ramp_last_peer = peer_bytes;
                let peer_traffic = peer_delta > 0 || peer_in_last_window;
                peer_in_last_window = peer_delta > 0;
                let peer_throughput = if elapsed > 0.0 {
                    peer_delta.max(0) as f64 / elapsed
                } else {
                    0.0
                };
                // 与吞吐同窗：本窗口内限速器令牌耗尽的等待次数增量。
                let limiter_waits_now = speed_limiter.throttle_waits();
                let limiter_waits_delta =
                    limiter_waits_now.saturating_sub(ramp_last_throttle_waits);
                ramp_last_throttle_waits = limiter_waits_now;
                ramp_last_time = now;

                // Soft 冷却计时：仅完整 tick 累加（短窗口不进此路径）。
                if !awaiting_ramp_eval
                    && let FreezeState::Soft {
                        ref mut ticks_waited,
                        ..
                    } = freeze
                {
                    *ticks_waited = ticks_waited.saturating_add(1);
                }

                // ---- 多路径调度：窗口采样 / 冷路径探索 / 完成时间抢占 ----
                // 连接稳态速率喂路径估计与段 rate_bps（拆分挑选与均衡切分），
                // 慢于最优路径完成时间判据的在途连接在当前字节处被抢占交接。
                let range_ok_now =
                    range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED;
                // app-limited 判定：只有限速器真正在节流的窗口，样本才反映
                // 限速器而非链路；限速值高于链路速率时连接并非 app-limited。
                let limiter_throttled = window_app_limited(
                    speed_limiter.limit(),
                    limiter_waits_delta,
                    throughput + peer_throughput,
                );
                sync_downloaded_from_shared(&mut segments, &seg_states);
                // 多网卡聚合：后台规划完成后在本窗挂入额外链路（冷路径，随后
                // 由下方探索逻辑各放 1 条真实分段连接实测）。
                multipath.poll_links(&nodes, sink, task_id).await;
                let mp_report = multipath.on_tick(
                    &nodes,
                    &mut segments,
                    now,
                    &multipath::TickGuards {
                        sampling: !limiter_throttled,
                        may_reroute: range_ok_now
                            && !serial_mode
                            && reject_quota == usize::MAX
                            && !limiter_throttled
                            && !conn_sensitive.load(Ordering::Relaxed)
                            && !reconnect_hostile.load(Ordering::Relaxed),
                        remaining_total: effective_total_bytes.saturating_sub(bytes),
                        protected_seg: open_ended_streaming,
                        window_throughput_bps: throughput,
                    },
                    task_id,
                );
                multipath.publish_route(&nodes, &segments, db, sink, task_id).await;
                // 冷路径探索：额外放出 1 个 worker 承载探索连接（采样即真实
                // 分段下载），不必等既有连接完成大段才轮到新租借。探索片须
                // 足以跨过慢启动窗口（只从剩余 ≥ 2×EXPLORE_MIN_PIECE 的段拆），
                // 且至多超出额度 1 个 worker。
                if mp_report.explore_worker_wanted
                    && alive <= allowed_workers
                    && !all_done(&segments)
                    && let Some(next) = try_split_largest(
                        &mut segments,
                        &mut next_index,
                        2 * crate::path_scheduler::EXPLORE_MIN_PIECE,
                        split_cost(&request_path, conn_bps_hint, split_window),
                    )
                {
                    let new_seg_idx = next.assignment.seg_index;
                    if let Err(error) = persist_segment_change(
                        db, task_id, &segments,
                        new_seg_idx, next.split_parent,
                    ).await {
                        worker_cancel.cancel();
                        for tx in &mut worker_assign_txs { *tx = None; }
                        final_error = Some(error);
                        break 'coordinator;
                    }
                    if let Some(parent_idx) = next.split_parent {
                        send_split_event(
                            sink, task_id, parent_idx, new_seg_idx,
                            &segments, false, scope,
                        );
                    }
                    rebuild_seg_states(&segments, &seg_states);
                    let worker_id = worker_assign_txs.len();
                    let (assign_tx, handle) = ctx.spawn(worker_id);
                    if assign_tx.try_send(next.assignment).is_err() {
                        if let Some(seg) = segments.get_mut(&new_seg_idx) {
                            seg.state = SegState::Pending;
                        }
                    } else {
                        worker_assign_txs.push(Some(assign_tx));
                        worker_handles.push(Some(handle));
                        alive += 1;
                    }
                }
                // 对端通道：只在源站此刻正常供数且允许随时重连时领取，否则退回的分段
                // 无人能接。
                if alive == 0 {
                    peers.release_stragglers();
                }
                peers_allowed = range_ok_now
                    && generation_evidence.has_active_response()
                    && !serial_mode
                    && reject_quota == usize::MAX
                    && !limiter_throttled
                    && !conn_sensitive.load(Ordering::Relaxed)
                    && !reconnect_hostile.load(Ordering::Relaxed);
                if peers_allowed {
                    peers.poll_open(|| peer_query(effective_total_bytes)).await;
                    match peers
                        .feed(&mut segments, &mut next_index, effective_total_bytes, open_ended_streaming)
                        .await
                    {
                        Ok(claimed) => for (child, parent) in claimed {
                            send_split_event(sink, task_id, parent, child, &segments, false, scope);
                        },
                        Err(error) => {
                            worker_cancel.cancel();
                            for tx in &mut worker_assign_txs { *tx = None; }
                            final_error = Some(error);
                            break;
                        }
                    }
                }
                let quiet_tick = multipath.take_quiet_tick();
                let migrating = mp_report.preempted > 0 || quiet_tick;

                // 正面学习采样：本窗口以 alive 条连接产生了真实吞吐且全程无
                // 拒绝/降级/连接敏感信号 → 该规模已被服务器实际接受。
                if throughput > 0.0
                    && reject_strikes == 0
                    && !serial_mode
                    && !conn_sensitive.load(Ordering::Relaxed)
                    && alive > proven_scale
                {
                    proven_scale = alive;
                }

                // Range 裁决门（hint 模式）：首响应未到（UNKNOWN）或已判不支持
                // （UNSUPPORTED，吸收合并已由 RangeVerdict 事件完成）时，跳过
                // 扩容与补充——裁决前除首 worker 的一次 bytes=0-0 探针外，
                // 绝不发出任何带 Range 的分段请求。
                let range_ok =
                    range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED;
                if !serial_mode && !all_done(&segments) && range_ok {
                    // 尾部判据：进入尾部即冻结连接额度、短路
                    // 自适应 collapse/shrink/expand，绝不因尾部固有的吞吐下降收缩
                    // 连接或学习域名上限；补 worker 循环仍按当前额度死磕剩余字节。
                    let remaining = (effective_total_bytes - bytes).max(0);
                    let tail = is_tail(remaining, worker_cap, effective_total_bytes);
                    let mut shrunk_this_tick = false;
                    if tail || migrating {
                        // 丢弃待评估的扩容：清 awaiting_ramp_eval 使下方 collapse
                        // 评估短路（不回滚、不写域名缓存、不改 freeze）。路径交接
                        // 期同理——吞吐波动来自改道而非连接额度。
                        awaiting_ramp_eval = false;
                        probe_window = false;
                    }
                    // 2. 评估上一次扩容/试探的效果。
                    if awaiting_ramp_eval {
                        awaiting_ramp_eval = false;
                        let was_probe = probe_window;
                        probe_window = false;
                        let verdict = match ramp_verdict(pre_grow_throughput, throughput) {
                            RampVerdict::Collapse if peer_traffic => RampVerdict::Freeze,
                            verdict => verdict,
                        };
                        if was_probe {
                            // 试探窗：Improved → 恢复 Active；Freeze/Collapse → 回滚
                            // 且**绝不写域名缓存**（试探崩塌 ≠ 真 Collapse）。
                            let attempts = match freeze {
                                FreezeState::Soft { attempts, .. } => attempts,
                                _ => 0,
                            };
                            let cooldown = match freeze {
                                FreezeState::Soft { cooldown, .. } => cooldown,
                                _ => RAMP_SOFT_PROBE_COOLDOWN_TICKS,
                            };
                            let (next, rollback) =
                                soft_probe_eval_transition(verdict, attempts, cooldown);
                            freeze = next;
                            if rollback {
                                let old = allowed_workers;
                                allowed_workers = pre_grow_workers.max(1);
                                beneficial_scale = beneficial_scale.min(allowed_workers);
                                log_info!(
                                    "[adaptive] task {} 软试探回滚：{} -> {}（verdict={:?}）",
                                    task_id,
                                    old,
                                    allowed_workers,
                                    verdict
                                );
                            } else {
                                // Improved：恢复正常倍增，受益规模同步到当前额度。
                                beneficial_scale = allowed_workers;
                                log_info!(
                                    "[adaptive] task {} 软试探成功：{} conns，恢复倍增扩容",
                                    task_id,
                                    allowed_workers
                                );
                            }
                        } else {
                            match verdict {
                                RampVerdict::Improved => {
                                    beneficial_scale = allowed_workers;
                                    let uncapped = in_task_uncap_ceiling(
                                        allow_hint_uncap
                                            && !uncap_disabled
                                            && reject_strikes == 0,
                                        domain_conn_cap(url),
                                        worker_cap,
                                        pre_grow_workers,
                                        allowed_workers,
                                        pre_grow_throughput,
                                        throughput,
                                        remaining,
                                    );
                                    let uncapped = spec
                                        .connection_cap()
                                        .map_or(uncapped, |l| uncapped.min(l.max(1)));
                                    if uncapped > worker_cap {
                                        log_info!(
                                            "[adaptive] task {} 任务内解封：{} -> {} conns \
                                             上限（{} -> {} 连接吞吐 {:.0} -> {:.0} B/s，\
                                             近线性增益）",
                                            task_id,
                                            worker_cap,
                                            uncapped,
                                            pre_grow_workers,
                                            allowed_workers,
                                            pre_grow_throughput,
                                            throughput
                                        );
                                        uncap_floor.get_or_insert(worker_cap);
                                        worker_cap = uncapped;
                                    }
                                }
                                RampVerdict::Collapse => {
                                    freeze = FreezeState::Hard;
                                    let old = allowed_workers;
                                    allowed_workers = pre_grow_workers.max(1);
                                    beneficial_scale = beneficial_scale.min(allowed_workers);
                                    // 多余 worker 完成当前段后经 Done 派工的额度检查
                                    // 自然退休；进行中的连接与已下数据零丢弃。
                                    // 备选路径承载过流量时连接规模混有代理连接，
                                    // 不学习为源站域名上限。
                                    if !multipath.alternates_used(&nodes) {
                                        record_domain_conn_cap_persist(
                                            url,
                                            allowed_workers as i32,
                                            db,
                                        );
                                    }
                                    log_info!(
                                        "[adaptive] task {} ramp collapse rollback: {} -> {} \
                                         conns, throughput {:.0} -> {:.0} B/s（回滚并记入域名上限）",
                                        task_id,
                                        old,
                                        allowed_workers,
                                        pre_grow_throughput,
                                        throughput
                                    );
                                }
                                RampVerdict::Freeze => {
                                    // 探索期：起步 hint 已被越过时回滚到扩容前规模
                                    // （多余 worker 自然退休），不写域名缓存。
                                    // fresh ramp（无 hint 或未越过 hint）停在扩容后规模。
                                    if start_hint.is_some_and(|h| pre_grow_workers >= h) {
                                        let old = allowed_workers;
                                        allowed_workers = pre_grow_workers.max(1);
                                        beneficial_scale =
                                            beneficial_scale.min(allowed_workers);
                                        log_info!(
                                            "[adaptive] task {} ramp freeze 回滚：{} -> {} \
                                             （pre_grow≥start_hint，不写域名缓存）",
                                            task_id,
                                            old,
                                            allowed_workers
                                        );
                                    }
                                    freeze = freeze_verdict_next_state(soft_probe_task_used);
                                    log_info!(
                                        "[adaptive] task {} ramp freeze at {} conns: throughput \
                                         {:.0} -> {:.0} B/s (no gain, state={:?})",
                                        task_id,
                                        allowed_workers,
                                        pre_grow_throughput,
                                        throughput,
                                        freeze
                                    );
                                }
                            }
                        }
                    }

                    // 2a'. 验证上一次持续劣化收缩：收缩后吞吐没有回升说明劣化
                    //      不是连接数惩罚（实测代理链路噪声让 Hetzner 任务 2 -> 1
                    //      连接后速度更低），撤销收缩并停用本任务的收缩机制。
                    if let Some((pre_workers, shrunk_bps, best_bps, windows)) = shrink_eval {
                        if tail || migrating {
                            shrink_eval = None;
                        } else if alive > allowed_workers {
                            // 收缩尚未生效：超额连接要做完手头的段才退休，这些窗口的
                            // 吞吐仍是旧规模的，不计入验证。
                        } else {
                            let best_bps = best_bps.max(throughput);
                            let windows = windows + 1;
                            match shrink_eval_verdict(shrunk_bps, best_bps, windows) {
                                ShrinkEval::Pending => {
                                    shrink_eval = Some((pre_workers, shrunk_bps, best_bps, windows));
                                }
                                ShrinkEval::Confirmed => shrink_eval = None,
                                ShrinkEval::Revert => {
                                    shrink_eval = None;
                                    shrink_disabled = true;
                                    let old = allowed_workers;
                                    allowed_workers = pre_workers.min(worker_cap).max(allowed_workers);
                                    shrunk_this_tick = true;
                                    log_info!(
                                        "[adaptive] task {} 撤销持续劣化收缩：{} -> {} conns \
                                         （收缩后最高 {:.0} B/s 未超过收缩时 {:.0} B/s，判为链路噪声）",
                                        task_id,
                                        old,
                                        allowed_workers,
                                        best_bps,
                                        shrunk_bps
                                    );
                                }
                            }
                        }
                    }

                    // 2b. 持续劣化收缩：以峰值窗口吞吐为参照。仅在非扩容评估期
                    //     （冻结后或额度已到顶——起步即被惩罚时扩容评估从未发生）
                    //     且存活数恰等于额度时计数：alive < allowed 是下载尾声
                    //     （worker 自然退休），alive > allowed 是回滚/收缩后的
                    //     过渡期（多余连接尚未退光、惩罚尚未解除），两者的低吞吐
                    //     都不是当前额度的责任。收缩不写域名缓存——单窗口证据
                    //     弱于扩容前后的直接对照，误学习会让同域名 24h 内全部降速。
                    //
                    //     峰值随时间衰减：启动瞬间的突发窗口（页缓存/链路 burst）
                    //     不该永久钉死参照系。每 tick 乘 RAMP_PEAK_DECAY，惩罚
                    //     检测只需 2 个窗口（4s），衰减对灵敏度无感。
                    let freeze_for_shrink = !matches!(freeze, FreezeState::Active);
                    peak_throughput *= RAMP_PEAK_DECAY;
                    if throughput > peak_throughput {
                        peak_throughput = throughput;
                        shrink_strikes = 0;
                    } else if !tail
                        && !migrating
                        && !peer_traffic
                        && !shrink_disabled
                        && shrink_eval.is_none()
                        && should_shrink(
                            throughput,
                            peak_throughput,
                            allowed_workers,
                            worker_cap,
                            alive,
                            freeze_for_shrink,
                            awaiting_ramp_eval,
                        )
                    {
                        shrink_strikes += 1;
                        if shrink_strikes >= RAMP_SHRINK_STRIKES {
                            shrink_strikes = 0;
                            let old = allowed_workers;
                            allowed_workers = (allowed_workers / 2).max(1);
                            beneficial_scale = beneficial_scale.min(allowed_workers);
                            shrunk_this_tick = true;
                            shrink_eval = Some((old, throughput, 0.0, 0));
                            // 收缩后至少进入 Soft 冷却，避免下一完整 tick 立即倍增回
                            // 原额度；冷却/试探期间仍劣化则升级 Hard。
                            freeze = sustained_shrink_next_state(freeze, soft_probe_task_used);
                            log_info!(
                                "[adaptive] task {} sustained degradation shrink: {} -> {} \
                                 conns, throughput {:.0} B/s < peak {:.0} × {:.2}",
                                task_id,
                                old,
                                allowed_workers,
                                throughput,
                                peak_throughput,
                                RAMP_COLLAPSE_FACTOR
                            );
                        }
                    } else {
                        shrink_strikes = 0;
                    }

                    // 3.+4. 补充与扩容（顺序敏感）：先把存活数补齐到当前额度，
                    //    再用【补齐后】的存活数判定扩容/软试探，扩容成功后立刻
                    //    补充新增额度。扩容每 tick 至多一次。
                    let mut expanded_this_tick = false;
                    loop {
                        // 按额度补充 worker：与 Done 派工同一逻辑（Pending 优先，
                        // 否则拆分最大 Active 段），启动与扩容共用 ctx.spawn 路径。
                        while alive < allowed_workers {
                            sync_downloaded_from_shared(&mut segments, &seg_states);
                            let Some(next) = find_next_work(
                                &mut segments,
                                &mut next_index,
                                effective_total_bytes,
                                current_min_split,
                                split_cost(&request_path, conn_bps_hint, split_window),
                            ) else {
                                break;
                            };
                            let new_seg_idx = next.assignment.seg_index;
                            if let Err(error) = persist_segment_change(
                                db, task_id, &segments,
                                new_seg_idx, next.split_parent,
                            ).await {
                                worker_cancel.cancel();
                                for tx in &mut worker_assign_txs { *tx = None; }
                                final_error = Some(error);
                                break 'coordinator;
                            }
                            if let Some(parent_idx) = next.split_parent {
                                send_split_event(
                                    sink, task_id, parent_idx, new_seg_idx,
                                    &segments, false, scope,
                                );
                            }
                            rebuild_seg_states(&segments, &seg_states);
                            let worker_id = worker_assign_txs.len();
                            let (assign_tx, handle) = ctx.spawn(worker_id);
                            // channel 刚创建（容量 4），try_send 不可能失败；防御回退。
                            if assign_tx.try_send(next.assignment).is_err() {
                                if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                    seg.state = SegState::Pending;
                                }
                                break;
                            }
                            worker_assign_txs.push(Some(assign_tx));
                            worker_handles.push(Some(handle));
                            alive += 1;
                        }

                        if expanded_this_tick || tail || shrunk_this_tick {
                            break;
                        }

                        // 软冻结 +1 试探（评估/shrink 之后、正常倍增之前）。
                        if soft_probe_ready(
                            freeze,
                            tail,
                            range_ok,
                            serial_mode,
                            conn_sensitive.load(Ordering::Relaxed),
                            reject_strikes,
                            alive,
                            allowed_workers,
                            worker_cap,
                            soft_probe_task_used,
                        ) {
                            pre_grow_throughput = throughput;
                            pre_grow_workers = allowed_workers;
                            awaiting_ramp_eval = true;
                            probe_window = true;
                            soft_probe_task_used =
                                soft_probe_task_used.saturating_add(1);
                            let old = allowed_workers;
                            allowed_workers = (allowed_workers + 1).min(worker_cap);
                            expanded_this_tick = true;
                            log_info!(
                                "[adaptive] task {} 软解冻试探：{} -> {}",
                                task_id,
                                old,
                                allowed_workers
                            );
                            continue;
                        }

                        // 正常倍增扩容：仅 Active 时 should_expand 的 frozen=false。
                        let expand_frozen = !matches!(freeze, FreezeState::Active);
                        if !should_expand(
                            expand_frozen,
                            conn_sensitive.load(Ordering::Relaxed),
                            alive,
                            allowed_workers,
                            worker_cap,
                            shrunk_this_tick,
                        ) {
                            break;
                        }
                        pre_grow_throughput = throughput;
                        pre_grow_workers = allowed_workers;
                        awaiting_ramp_eval = true;
                        probe_window = false;
                        let old = allowed_workers;
                        allowed_workers = (allowed_workers * 2).min(worker_cap);
                        expanded_this_tick = true;
                        log_info!(
                            "[adaptive] task {} ramp up: {} -> {} (cap={}), \
                             throughput={:.0} B/s, range_ok=true",
                            task_id,
                            old,
                            allowed_workers,
                            worker_cap,
                            throughput
                        );
                    }
                }

                // 5. 存活性兜底：ctx 持有 event_tx，worker 全部退出（如 panic）
                //    不再触发 channel 关闭。若无存活 worker、任务未完成且上面的
                //    补充循环也无法开工，退出事件循环——交由第 8 步完整性检查
                //    报错，与旧实现 channel-close 路径语义等价。
                if alive == 0 && !peers.busy() && revive_at.is_none() && !all_done(&segments) {
                    log_info!(
                        "[coordinator] task {} 所有 worker 已退出但任务未完成，退出事件循环",
                        task_id
                    );
                    break;
                }
            }

            // --- 对端通道结束 --------------------------------------------
            (seg_index, end) = peers.next() => {
                sync_downloaded_from_shared(&mut segments, &seg_states);
                let done = matches!(end, peer::LaneEnd::Done);
                if let peer::LaneEnd::Fatal(error) = end {
                    worker_cancel.cancel();
                    for tx in &mut worker_assign_txs { *tx = None; }
                    final_error = Some(error);
                    break;
                }
                let mut untouched = false;
                if let Some(seg) = segments.get_mut(&seg_index) {
                    untouched = seg.downloaded_bytes == 0;
                    seg.state = if done || seg.remaining() == 0 {
                        SegState::Completed
                    } else {
                        SegState::Pending
                    };
                }
                let tidied = if untouched {
                    peers.forget(seg_index).await
                } else {
                    peers.join_neighbours(&mut segments, seg_index).await
                };
                if let Err(error) = tidied {
                    worker_cancel.cancel();
                    for tx in &mut worker_assign_txs { *tx = None; }
                    final_error = Some(error);
                    break;
                }
                rebuild_seg_states(&segments, &seg_states);
                if all_done(&segments) {
                    for tx in &mut worker_assign_txs { *tx = None; }
                    break;
                }
                // 不等下一个节拍：对端越快，空等的比例越大。
                if done && peers_allowed {
                    match peers
                        .feed(&mut segments, &mut next_index, effective_total_bytes, open_ended_streaming)
                        .await
                    {
                        Ok(claimed) => for (child, parent) in claimed {
                            send_split_event(sink, task_id, parent, child, &segments, false, scope);
                        },
                        Err(error) => {
                            worker_cancel.cancel();
                            for tx in &mut worker_assign_txs { *tx = None; }
                            final_error = Some(error);
                            break;
                        }
                    }
                }
                // HTTP 可能已因无事可做全部退休：退回的分段需要一条新连接。
                if !done
                    && revive_at.is_none()
                    && worker_assign_txs.iter().all(Option::is_none)
                {
                    revive_at = Some(Instant::now());
                    ramp_interval.reset_immediately();
                }
            }

            // --- UI progress snapshot ------------------------------------
            // 单点汇总：字段与原 worker 内 200ms 上报完全一致（status=1、
            // downloaded_bytes 包含在途已写字节；total_bytes 取
            // total_override 或 planned_total、segment_details 经 map_snapshot）。
            _ = ui_interval.tick() => {
                if progress_tx.is_closed() { continue; }
                let current_total = byte_counts.displayed();
                let report_total = if scope.total_override > 0 {
                    scope.total_override
                } else {
                    planned_total.load(Ordering::Relaxed)
                };
                let (snapshot, mut runtime) = sampled_http_runtime(
                    task_id, report_total, worker_cap as u32, &seg_states, scope,
                    &generation_evidence.tracker,
                );
                runtime.source_bytes = sample_run_source_bytes(
                    &nodes, &mut segments, &seg_states, byte_counts.peer_bytes(), source_base, &mut source_peak,
                );
                if progress_tx
                    .send(ProgressUpdate {
                        task_id: task_id.to_string(),
                        downloaded_bytes: current_total + scope.base,
                        transfer_bytes: byte_counts.received(),
                        staged_download: spec.verifies_replacement(),
                        total_bytes: report_total,
                        status: 1,
                        error_message: String::new(),
                        file_name: String::new(),
                        segment_details: Some(snapshot),
                        runtime: Some(runtime),
                        ..Default::default()
                    })
                    .await.is_err() {
                    tracing::debug!("HTTP progress receiver closed");
                }
            }

            // --- Durable segment progress batch flush --------------------
            // 抽干 worker 侧 durable 水位，过滤 Completed/未知段后一次事务批量写。
            // 完成写仍由 worker 覆盖 fsync 后立即落库，不经本通道。
            _ = db_flush_interval.tick() => {
                if sample_run_source_bytes(
                    &nodes, &mut segments, &seg_states, byte_counts.peer_bytes(), source_base, &mut source_peak,
                )
                .is_some()
                {
                    flush_source_bytes(db, task_id, spawn_gen, source_peak, &mut source_flushed)
                        .await;
                }
                let rows = take_durable_progress_rows(&durable_progress, &segments);
                if !rows.is_empty()
                    && let Err(e) = db
                        .update_segments_progress_batch(task_id, spawn_gen, &rows)
                        .await
                {
                    log_info!(
                        "[coordinator] task {} durable batch flush failed (non-fatal): {}",
                        task_id,
                        e
                    );
                }
            }

        }
    }

    peers.stop(&mut final_error).await;

    // Drain events while joining: a stopped coordinator must not leave workers
    // blocked on a full event channel during cancellation or error cleanup.
    for handle in &mut worker_handles {
        if let Some(mut handle) = handle.take() {
            loop {
                tokio::select! {
                    joined = &mut handle => {
                        if let Err(error) = joined {
                            if error.is_cancelled() { tracing::debug!("HTTP worker cancelled"); }
                            else {
                                crate::logger::report_warning("http-coordinator", "join worker", &error);
                                if matches!(final_error, None | Some(DownloadError::Cancelled)) {
                                    final_error = Some(DownloadError::Other(format!("HTTP worker join failed: {error}")));
                                }
                            }
                        }
                        break;
                    }
                    Some(event) = event_rx.recv() => record_shutdown_worker_event(event, &mut final_error),
                }
            }
        }
    }
    while let Ok(event) = event_rx.try_recv() {
        record_shutdown_worker_event(event, &mut final_error);
    }
    // Preserve range geometry after the last body reader leaves.
    let (snapshot, mut runtime) = sampled_http_runtime(
        task_id,
        if scope.total_override > 0 {
            scope.total_override
        } else {
            planned_total.load(Ordering::Relaxed)
        },
        worker_cap as u32,
        &seg_states,
        scope,
        &generation_evidence.tracker,
    );
    runtime.source_bytes = sample_run_source_bytes(
        &nodes,
        &mut segments,
        &seg_states,
        byte_counts.peer_bytes(),
        source_base,
        &mut source_peak,
    );
    let replacement_failure_geometry = if final_error.is_some() && spec.verifies_replacement() {
        Some((snapshot, runtime))
    } else {
        sink.emit(EngineEvent::TaskRuntimeChanged(runtime));
        None
    };

    // 多路径：主导链路最终定论 + 各路径实测估计写入跨任务先验（成功与
    // 取消/失败同样有效——估计来自已发生的真实传输）。
    sync_downloaded_from_shared(&mut segments, &seg_states);
    multipath
        .publish_route(&nodes, &segments, db, sink, task_id)
        .await;
    multipath.record_priors(&nodes, db);

    // 抽干剩余 durable 水位（循环退出后 interval 不再 tick）。
    {
        let rows = take_durable_progress_rows(&durable_progress, &segments);
        if !rows.is_empty()
            && let Err(e) = db
                .update_segments_progress_batch(task_id, spawn_gen, &rows)
                .await
        {
            log_info!(
                "[coordinator] task {} final durable batch failed (non-fatal): {}",
                task_id,
                e
            );
        }
    }

    log_info!(
        "[coordinator] task {} disk: grow_on_write={} segments={} {}",
        task_id,
        !file_layout.preallocates(),
        segments.len(),
        sync_gate.stats()
    );

    // 加速来源累计的最终增量（worker 已全部退出，在途租约已并入槽位回报）。
    flush_source_bytes(db, task_id, spawn_gen, source_peak, &mut source_flushed).await;

    if let Some(err) = final_error {
        // Report traffic from rejected attempts that arrived after the final UI tick.
        if let (Some(transfer_bytes), Some((snapshot, runtime))) =
            (byte_counts.received(), replacement_failure_geometry)
            && progress_tx
                .send(ProgressUpdate {
                    task_id: task_id.to_owned(),
                    downloaded_bytes: byte_counts.retained() + scope.base,
                    transfer_bytes: Some(transfer_bytes),
                    staged_download: true,
                    total_bytes: if scope.total_override > 0 {
                        scope.total_override
                    } else {
                        planned_total.load(Ordering::Relaxed)
                    },
                    status: 1,
                    segment_details: Some(snapshot),
                    runtime: Some(runtime),
                    ..Default::default()
                })
                .await
                .is_err()
        {
            tracing::debug!("HTTP progress receiver closed");
        }
        return Err(err);
    }

    // ----- 8. Final verification --------------------------------------------
    // Sync one last time to get the most accurate downloaded_bytes.
    sync_downloaded_from_shared(&mut segments, &seg_states);

    let seg_total: i64 = segments.values().map(|s| s.downloaded_bytes).sum();
    if seg_total < effective_total_bytes {
        return Err(DownloadError::Other(format!(
            "coordinator: incomplete download, segments total={} expected={}",
            seg_total, effective_total_bytes
        )));
    }

    // Verify byte-range coverage as a final safety net.
    if let Err(msg) = validate_coverage(&segments, effective_total_bytes) {
        return Err(DownloadError::Other(format!(
            "coordinator: post-download coverage error: {}",
            msg
        )));
    }

    peers
        .settle(
            effective_total_bytes,
            source_base.peer + byte_counts.peer_bytes(),
            || peer_query(effective_total_bytes),
        )
        .await?;

    // 确有嫌疑的多段下载（探测基线带 validator 却被分段 206 剥离 / 出现被容忍的
    // Last-Modified 漂移，见 `content_audit_warranted`）：HTTP 层无 ETag 可逐段比对
    // （If-Range 按设计不发），文件中途被替换会静默拼成新旧混合的损坏文件。以内容
    // 采样补一道审计；仅在拿到确凿矛盾时判 VersionChanged（上层清盘后单流重下新
    // 版本），审计本身失败/无结论一律放行；每个任务至多一次审计触发的重下。
    // 配额型端点（发生过吸收合并、新连接必被拒）不再额外打扰：审计请求注定被拒且可能
    // 消耗 token。
    if segments.len() > 1
        && generation_evidence.content_audit_warranted(etag, last_modified)
        && splice_audit::redownload_allowed(task_id)
        && !reconnect_hostile.load(Ordering::Relaxed)
        && let Some(client) = nodes.sys_client()
        && let Some(offset) = splice_audit::find_version_mismatch(
            &client,
            url,
            spec.as_ref(),
            dest,
            effective_total_bytes,
            cancel_token,
        )
        .await
    {
        splice_audit::record_redownload(task_id);
        log_info!(
            "[coordinator] task {} 版本证据缺失，完成后内容采样在偏移 {} 处与服务器当前版本不符——文件在下载中被替换，回退重下",
            task_id,
            offset
        );
        return Err(DownloadError::VersionChanged(format!(
            "post-download content audit: bytes at offset {offset} differ from the server's \
             current version (no ETag was available to detect a mid-download replacement)"
        )));
    }

    // Flush the authoritative in-memory downloaded_bytes (already capped to
    // segment size) back to the DB in a single transaction.  This is the
    // canonical final state: any overshoot from the split race is corrected
    // here, ensuring run_download_inner's integrity check sees correct totals.
    let flush_updates: Vec<(i32, i64)> = segments
        .values()
        .map(|s| (s.index, s.downloaded_bytes))
        .collect();
    db.flush_segments_progress(task_id, flush_updates).await?;
    // The coordinator's last geometry must reach the reporter before the caller's
    // completion frame; a fast download may never have hit the periodic tick.
    let report_total = if scope.total_override > 0 {
        scope.total_override
    } else {
        planned_total.load(Ordering::Relaxed)
    };
    let (snapshot, mut runtime) = sampled_http_runtime(
        task_id,
        report_total,
        worker_cap as u32,
        &seg_states,
        scope,
        &generation_evidence.tracker,
    );
    runtime.source_bytes = sample_run_source_bytes(
        &nodes,
        &mut segments,
        &seg_states,
        byte_counts.peer_bytes(),
        source_base,
        &mut source_peak,
    );
    if progress_tx
        .send(ProgressUpdate {
            task_id: task_id.to_owned(),
            downloaded_bytes: seg_total + scope.base,
            transfer_bytes: byte_counts.received(),
            staged_download: spec.verifies_replacement(),
            total_bytes: report_total,
            status: 1,
            segment_details: Some(snapshot),
            runtime: Some(runtime),
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("HTTP progress receiver closed");
    }

    // ----- 9. 正面域名学习 --------------------------------------------------
    // 任务全程无拒绝/降级/连接敏感信号且以多连接规模真实运行过 → 把
    // proven ∩ beneficial（受益过的规模，而非仅被接受过的规模）记为同域名
    // 起步提示。Freeze 不回滚场景下 proven 可能棘轮抬升，beneficial 钳制之。
    // 出现过任何拒绝信号的路径绝不记录——那些观察已由负面 cap 面接管。
    let hint_scale = beneficial_hint_scale(proven_scale, beneficial_scale);
    if hint_scale > RAMP_INITIAL_WORKERS
        && reject_strikes == 0
        && revives_used == 0
        && !serial_mode
        && !conn_sensitive.load(Ordering::Relaxed)
        && !multipath.alternates_used(&nodes)
    {
        record_domain_conn_hint_persist(url, hint_scale as i32, db);
    }

    notify_completed(
        effective_total_bytes,
        source_base.peer + byte_counts.peer_bytes(),
    );
    Ok(effective_total_bytes)
}

// ---------------------------------------------------------------------------
// Helper: check completion
// ---------------------------------------------------------------------------

fn has_other_in_flight(segments: &BTreeMap<i32, LiveSegment>, failed_index: i32) -> bool {
    segments
        .values()
        .any(|s| s.index != failed_index && s.state == SegState::Active)
}

// ---------------------------------------------------------------------------
// Helpers: shared state synchronization
// ---------------------------------------------------------------------------

/// 共享 seg_states 中某段的位置。向量恒由 `BTreeMap` 按段索引升序重建
/// （[`build_seg_state_vec`] / [`rebuild_seg_states`]），worker 每个 chunk 查两次，
/// 二分查找把 64～512 段时的线性扫描降到对数；顺序不变式意外被破坏时退回线性扫描。
fn seg_state_pos(states: &[SegmentProgressInfo], seg_idx: i32) -> Option<usize> {
    states
        .binary_search_by_key(&seg_idx, |s| s.index)
        .ok()
        .or_else(|| states.iter().position(|s| s.index == seg_idx))
}

/// Build a fresh `Vec<SegmentProgressInfo>` from the segment map.
fn build_seg_state_vec(segments: &BTreeMap<i32, LiveSegment>) -> Vec<SegmentProgressInfo> {
    segments
        .values()
        .map(|s| SegmentProgressInfo {
            index: s.index,
            start_byte: s.start_byte,
            end_byte: s.end_byte,
            downloaded_bytes: s.downloaded_bytes,
            active: None,
        })
        .collect()
}

/// HTTP 429 Too Many Requests 判定：明确的限流信号，窗口过去后同一请求可成功。
fn is_http_429(e: &DownloadError) -> bool {
    matches!(
        e,
        DownloadError::Request(req_err)
            if req_err.status() == Some(reqwest::StatusCode::TOO_MANY_REQUESTS)
    )
}

/// HTTP 400 Bad Request 判定。
///
/// 配额型下载端点（fnOS `multiple-download?token=`：一个 token 只允许固定次数
/// 成功 GET）对超额请求返回 400 而非 403/429。coordinator 仅在同 generation
/// 仍有其他请求在途时把 400 归入连接级拒绝走降级；且 400 绝不写入域名连接数
/// 缓存（语义宽泛，避免把坏 URL 学习成主机级降速）。
fn is_http_400(e: &DownloadError) -> bool {
    matches!(
        e,
        DownloadError::Request(req_err)
            if req_err.status() == Some(reqwest::StatusCode::BAD_REQUEST)
    )
}

/// A replacement range may write beyond its old checkpoint, but those bytes
/// must not become resumable until the complete response is verified and synced.
struct ProvisionalSegmentProgress<'a> {
    counts: &'a ReplacementByteCounts,
    seg_states: &'a Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    seg_idx: i32,
    initial: i64,
    written: i64,
}

impl ProvisionalSegmentProgress<'_> {
    fn advance(&mut self, written: i64) {
        self.written += written;
        self.counts.displayed.fetch_add(written, Ordering::Relaxed);
        update_seg_state(self.seg_states, self.seg_idx, self.initial + self.written);
    }
}

impl Drop for ProvisionalSegmentProgress<'_> {
    fn drop(&mut self) {
        if self.written > 0 {
            update_seg_state(self.seg_states, self.seg_idx, self.initial);
            self.counts
                .displayed
                .fetch_sub(self.written, Ordering::Relaxed);
        }
    }
}
