//! 分段进度上报与来源字节统计。

use super::SegState;
use super::multipath;
use super::seg_state_pos;
use super::split::LiveSegment;
use crate::cdn::NodePool;
use crate::db::Db;
use crate::job::SegmentProgressInfo;
use crate::logger::log_info;
use crate::model::SourceBytes;
use crate::model::TaskRuntime;
use crate::model::TaskSegment;
use crate::transfer_activity::TransferTracker;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::Ordering;

/// Progress report interval to the client UI.
pub(super) const UI_REPORT_INTERVAL_MS: u128 = 200;

/// 子范围下载的任务级上报映射（轨对等「一任务多资源」场景）。
///
/// coordinator 内部【始终】以本资源相对坐标工作——段行、Range 头、扩容、
/// 完整性校验全部不变；仅在两个发射边界（`ProgressUpdate`、`SegmentSplit`）
/// 把坐标平移进任务空间，并按 `owns_task_total` 抑制任务级 `tasks.total_bytes`
/// 写入（子范围时由宿主统一校准）。HTTP 整任务路径用
/// [`ReportScope::whole_task`]，行为逐字节不变。
#[derive(Clone, Copy)]
pub struct ReportScope {
    /// 任务坐标偏移（= 前序资源已占字节）。ProgressUpdate.downloaded_bytes
    /// 与快照/拆分事件的字节区间都加上它。
    pub base: i64,
    /// ProgressUpdate.total_bytes 的覆盖值（>0 生效；0 = 报 planned_total）。
    pub total_override: i64,
    /// 是否允许写 tasks.total_bytes（整任务 true；子范围 false，防止单资源
    /// 长度覆盖任务级总量）。
    pub owns_task_total: bool,
    /// 本资源 `total_bytes` 为权威值（来自 206 Content-Range 分母等强证据）：
    /// resume 漂移吸附与 Content-Range 扩容检查采【零容差】。防止段行被
    /// 「另一轨/另一画质」的近长残留在 1%/1MiB 容差窗口内错认——那会静默
    /// 截断尾部或错拼两种版本的字节。整任务 probe 路径保持既有容差。
    pub strict_total: bool,
}

pub(super) fn sampled_http_runtime(
    task_id: &str,
    total_bytes: i64,
    parallelism_limit: u32,
    seg_states: &StdMutex<Vec<SegmentProgressInfo>>,
    scope: ReportScope,
    tracker: &TransferTracker,
) -> (Vec<SegmentProgressInfo>, TaskRuntime) {
    let sample_sequence = crate::transfer_activity::next_sample_sequence();
    let snapshot = seg_states.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut snapshot = scope.map_snapshot(snapshot);
    let (active_transfers, active_indices) = tracker.snapshot();
    for segment in &mut snapshot {
        if segment.index >= 0 {
            segment.active = Some(active_indices.contains(&segment.index));
        }
    }
    let runtime = TaskRuntime {
        task_id: task_id.to_owned(),
        sampled_at_ms: chrono::Utc::now().timestamp_millis(),
        sample_sequence,
        active_transfers: Some(active_transfers),
        connected_peers: None,
        parallelism_limit: Some(parallelism_limit),
        total_bytes,
        segments: snapshot
            .iter()
            .map(|s| TaskSegment {
                index: s.index,
                start_byte: s.start_byte,
                end_byte: s.end_byte,
                downloaded_bytes: s.downloaded_bytes,
                active: s.active,
            })
            .collect(),
        // 来源累计由持有节点池的调用方按需回填；这里不做归因。
        source_bytes: None,
        recording: None,
        hls_fragments: None,
    };
    (snapshot, runtime)
}

/// 多路径池下本次运行的加速来源累计 + 已落库基数（供 `TaskRuntime.source_bytes`）。
///
/// `peer_bytes` 是本次运行中由对端提供的字节。单直连且没有对端数据时返回 `None`：不做来源归因。`peak` 保持本次运行
/// 累计单调不减——在途租约进度可能因段拆分 / 租约归还的瞬间口径差短暂回落，
/// 单调化后 UI 与落库增量都不会抖动或重复计数。整池一次加锁，仅随既有周期 tick
/// 调用，不进入逐块热路径。
pub(super) fn sample_run_source_bytes(
    nodes: &NodePool,
    segments: &mut BTreeMap<i32, LiveSegment>,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    peer_bytes: i64,
    base: SourceBytes,
    peak: &mut SourceBytes,
) -> Option<SourceBytes> {
    let mut run = if nodes.is_multi() {
        sync_downloaded_from_shared(segments, seg_states);
        nodes.source_bytes(&multipath::in_flight(nodes, segments))
    } else if peer_bytes > 0 || base.peer > 0 {
        SourceBytes::default()
    } else {
        return None;
    };
    run.peer = peer_bytes;
    *peak = peak.max(run);
    Some(base.saturating_add(*peak))
}

/// 把本次运行新增的加速来源字节落库（`run` 为单调累计，`flushed` 为已落库部分）。
/// 仅成功后推进 `flushed`，失败下一 tick 重试同一增量，绝不重复计数。
pub(super) async fn flush_source_bytes(
    db: &Db,
    task_id: &str,
    spawn_gen: i64,
    run: SourceBytes,
    flushed: &mut SourceBytes,
) {
    let delta = run.saturating_sub(*flushed);
    if delta.is_zero() {
        return;
    }
    match db.add_task_source_bytes(task_id, spawn_gen, delta).await {
        Ok(()) => *flushed = flushed.max(run),
        Err(e) => log_info!(
            "[coordinator] task {} source bytes flush failed (non-fatal): {e:#}",
            task_id
        ),
    }
}

pub(super) struct SegmentByteCounts {
    // Bytes that can be retained across a failed response. Normal ranges
    // checkpoint incrementally; replacement ranges only add to this on commit.
    pub(super) retained: AtomicI64,
    /// 其中由对端提供的部分；不计入 HTTP 吞吐，否则会误导连接数的扩缩判断。
    pub(super) peer: AtomicI64,
    pub(super) replacement: Option<ReplacementByteCounts>,
}

pub(super) struct ReplacementByteCounts {
    pub(super) displayed: AtomicI64,
    pub(super) received: AtomicI64,
}

/// Sync the coordinator's `downloaded_bytes` for Active segments from the
/// shared state (which workers update in real-time).
///
/// Without this, `try_split_largest` would calculate split points based on
/// the initial `downloaded_bytes` at assignment time, potentially placing the
/// split within an already-downloaded region.
pub(super) fn sync_downloaded_from_shared(
    segments: &mut BTreeMap<i32, LiveSegment>,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
) {
    let snapshot = match seg_states.lock() {
        Ok(guard) => guard.clone(),
        Err(e) => e.into_inner().clone(),
    };
    for info in &snapshot {
        if let Some(seg) = segments.get_mut(&info.index)
            && matches!(seg.state, SegState::Active | SegState::External)
        {
            seg.downloaded_bytes = info.downloaded_bytes;
        }
    }
}

/// Update a single segment's `downloaded_bytes` in the shared visualization state.
///
/// **Ownership contract for `seg_states[i]`** (Single-Writer Principle):
///
/// | Field             | Writer                         | Reader                    |
/// |-------------------|--------------------------------|---------------------------|
/// | `downloaded_bytes`| **worker** (this function)     | coordinator (`sync_downloaded_from_shared`) |
/// | `end_byte`        | **coordinator** (`rebuild_seg_states` after split) | worker (boundary check) |
/// | `start_byte`      | coordinator (immutable post-split) | worker / UI               |
/// | `index`           | coordinator (immutable post-split) | worker / UI               |
///
/// Historically this function also wrote `end_byte` using the worker's locally
/// cached `effective_end`, which races with `rebuild_seg_states`: if the
/// coordinator shrinks `end_byte` to trigger a split between the worker
/// reading `effective_end` and writing it back, the worker would clobber the
/// new boundary, miss the split, and continue downloading into the child
/// segment's range — defeating the entire dynamic-split mechanism.
pub(super) fn update_seg_state(
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    seg_idx: i32,
    downloaded_bytes: i64,
) {
    if let Ok(mut states) = seg_states.lock()
        && let Some(pos) = seg_state_pos(&states, seg_idx)
    {
        states[pos].downloaded_bytes = downloaded_bytes;
        // Intentionally do NOT touch `end_byte` — it is owned by the
        // coordinator (see `rebuild_seg_states`).
    }
}

impl ReportScope {
    /// 整任务下载（HTTP 单资源路径）：零偏移、不覆盖总量、拥有任务级写入。
    #[must_use]
    pub fn whole_task() -> Self {
        Self {
            base: 0,
            total_override: 0,
            owns_task_total: true,
            strict_total: false,
        }
    }

    /// 把本资源相对的分段快照映射进任务坐标：区间 +base；base>0 时前插一个
    /// 覆盖 [0, base) 的 100% 前缀段（index=-1 哨兵；真实段索引不动，保持
    /// SegmentSplit 事件与快照的索引精确关联）。
    fn map_snapshot(&self, mut snapshot: Vec<SegmentProgressInfo>) -> Vec<SegmentProgressInfo> {
        if self.base <= 0 {
            return snapshot;
        }
        for s in &mut snapshot {
            s.start_byte += self.base;
            s.end_byte += self.base;
        }
        snapshot.insert(
            0,
            SegmentProgressInfo {
                index: -1,
                start_byte: 0,
                end_byte: self.base - 1,
                downloaded_bytes: self.base,
                active: None,
            },
        );
        snapshot
    }
}

impl SegmentByteCounts {
    pub(super) fn new(baseline: i64, verifies_replacement: bool) -> Self {
        Self {
            retained: AtomicI64::new(baseline),
            peer: AtomicI64::new(0),
            replacement: verifies_replacement.then(|| ReplacementByteCounts {
                displayed: AtomicI64::new(baseline),
                received: AtomicI64::new(0),
            }),
        }
    }

    pub(super) fn retained(&self) -> i64 {
        self.retained.load(Ordering::Relaxed)
    }

    pub(super) fn peer_bytes(&self) -> i64 {
        self.peer.load(Ordering::Relaxed)
    }

    /// 源站提供的部分：判断源站是否给过数据时不能算上对端。
    pub(super) fn origin_bytes(&self) -> i64 {
        self.retained() - self.peer_bytes()
    }

    pub(super) fn displayed(&self) -> i64 {
        self.replacement
            .as_ref()
            .map_or_else(|| self.retained(), |p| p.displayed.load(Ordering::Relaxed))
    }

    pub(super) fn received(&self) -> Option<i64> {
        self.replacement
            .as_ref()
            .map(|p| p.received.load(Ordering::Relaxed))
    }

    pub(super) fn throughput_count(&self) -> i64 {
        self.received().unwrap_or_else(|| self.origin_bytes())
    }
}
