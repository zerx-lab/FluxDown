//! 点播传输：乱序窗口、检查点与进度采样。

use super::segment::SegmentMeter;
use super::size_estimate::TaskProgress;
use super::write_failure;
use crate::downloader::DB_SAVE_INTERVAL_SECS;
use crate::error::DownloadError;
use crate::job::DownloadParams;
use crate::job::ProgressSender;
use crate::job::ProgressUpdate;
use crate::model::TaskRuntime;
use crate::transfer_activity::TransferTracker;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

pub(super) fn hls_runtime(
    task_id: &str,
    tracker: &TransferTracker,
    limit: u32,
    fragments: Option<(u64, u64)>,
) -> TaskRuntime {
    TaskRuntime {
        task_id: task_id.to_owned(),
        sampled_at_ms: chrono::Utc::now().timestamp_millis(),
        sample_sequence: crate::transfer_activity::next_sample_sequence(),
        active_transfers: Some(tracker.active()),
        connected_peers: None,
        parallelism_limit: Some(limit),
        total_bytes: 0,
        segments: Vec::new(),
        hls_fragments: fragments,
        recording: fragments.is_none().then_some("hls"),
        ..Default::default()
    }
}

/// 点播 / 直播共用的进度帧:落盘字节表示进度,接收字节用于测速,附活跃连接采样。
/// `total` 0 = 未知(直播,或点播首段落盘前且无码率先验)。
pub(super) fn hls_progress(
    task_id: &str,
    meter: &SegmentMeter,
    written: i64,
    total: i64,
    limit: u32,
    fragments: Option<(u64, u64)>,
) -> ProgressUpdate {
    ProgressUpdate {
        task_id: task_id.to_owned(),
        downloaded_bytes: written,
        transfer_bytes: Some(meter.received()),
        total_bytes: total,
        status: 1,
        runtime: Some(hls_runtime(task_id, &meter.tracker, limit, fragments)),
        ..Default::default()
    }
}

/// 追加一个分片（`init` 为需要先写的 init 段），返回写入的字节数。
///
/// tokio 的后台写错误到下一次操作才返回：不先 flush 就计数，磁盘写满时会把残缺的分片
/// 记成已完成，续传后成品中间留下空洞。
pub(super) async fn append_segment<W: tokio::io::AsyncWrite + Unpin>(
    file: &mut W,
    init: Option<&[u8]>,
    media: &[u8],
) -> std::io::Result<i64> {
    let mut written = 0;
    for chunk in init.into_iter().chain(std::iter::once(media)) {
        file.write_all(chunk).await?;
        written += chunk.len() as i64;
    }
    file.flush().await?;
    Ok(written)
}

/// 写续传检查点：先把 `path` 的数据刷到磁盘。续传会跳过检查点声明的字节，
/// 只写进系统缓存的话，掉电后成品中间会留下坏块。
pub(super) async fn save_checkpoint(
    file: &mut File,
    path: &Path,
    db: &crate::db::Db,
    key: &str,
    value: &str,
) -> Result<(), DownloadError> {
    crate::output::sync_written(file, path).await?;
    db.set_config(key, value).await?;
    Ok(())
}

// Preserve the original transfer error unless a pause could not flush the file.
// The caller advances its published prefix only if this final save succeeds.
pub(super) async fn finish_checkpoint(
    file: &mut File,
    path: &Path,
    db: &crate::db::Db,
    key: &str,
    checkpoint: Option<&str>,
    fatal: &mut Option<DownloadError>,
) -> bool {
    let written = if checkpoint.is_some() {
        crate::output::sync_written(file, path).await
    } else {
        file.flush().await
    };
    if let Err(error) = written {
        match fatal {
            None => *fatal = Some(error.into()),
            Some(DownloadError::Cancelled) => *fatal = Some(write_failure(error)),
            Some(_) => crate::logger::report_warning("hls-download", "flush final prefix", &error),
        }
        return false;
    }
    if let Some(value) = checkpoint
        && let Err(error) = db.set_config(key, value).await
    {
        if fatal.is_none() {
            *fatal = Some(error.into());
        } else {
            crate::logger::report_warning("hls-download", "persist final checkpoint", &error);
        }
        return false;
    }
    true
}

/// 随作用域结束(含 panic 展开)中止后台任务,避免采样器泄漏。
pub(super) struct AbortOnDrop(pub(super) tokio::task::JoinHandle<()>);

/// Upper bound on concurrent segment downloads.
///
/// Capped at 16 to bound CDN per-IP connection pressure: HLS playlists often
/// have hundreds of tiny segments, and opening dozens of parallel connections
/// to a single streaming CDN risks tripping per-IP limits or throttling.
/// This ceiling is intentionally independent of `build_client`'s idle-pool
/// size (`pool_max_idle_per_host`, sized for the 64-segment HTTP path) —
/// the pool is large enough to keep every HLS connection warm regardless.
pub(super) const MAX_HLS_CONCURRENCY: usize = 16;

/// Concurrency used when the user left the segment count on "auto"
/// (`segment_count <= 0`). Conservative enough to help every playlist without
/// hammering small CDNs.
pub(super) const DEFAULT_HLS_CONCURRENCY: usize = 8;

/// 乱序窗口:派发位置最多领先写盘位置 `并发数 × 该值` 段。队首段慢时其余连接最多
/// 先跑这么远;更大只会让暂停 / 出错时丢弃的内存缓冲变多。
pub(super) const REORDER_AHEAD_PER_CONNECTION: usize = 8;

/// 续传检查点节流间隔。检查点只声明"已完整落盘的连续前缀",落后不影响正确性
/// (续传时截断到检查点、重下其后的段),退出时另行补写最新前缀。
pub(super) const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(DB_SAVE_INTERVAL_SECS);

/// Pick the number of segments to download in parallel.
///
/// Derived from the user-configured `segment_count` (the same knob the
/// multi-segment HTTP downloader uses), clamped to `[1, MAX_HLS_CONCURRENCY]`
/// and never exceeding the number of segments actually left to download.
/// `segment_count <= 0` means "auto" → `DEFAULT_HLS_CONCURRENCY`.
pub(super) fn hls_concurrency(segment_count: i32, remaining_segments: usize) -> usize {
    let requested = if segment_count <= 0 {
        DEFAULT_HLS_CONCURRENCY
    } else {
        segment_count as usize
    };
    requested
        .clamp(1, MAX_HLS_CONCURRENCY)
        .min(remaining_segments.max(1))
}

/// 续传检查点:`idx:byte_offset:media_sequence[:variant]`。
pub(super) fn format_resume_checkpoint(
    idx: usize,
    bytes: i64,
    media_sequence: u64,
    variant: Option<&str>,
) -> String {
    match variant {
        Some(v) => format!("{idx}:{bytes}:{media_sequence}:{v}"),
        None => format!("{idx}:{bytes}:{media_sequence}"),
    }
}

/// Parse an HLS resume checkpoint string.
///
/// 支持的格式(向后兼容):
/// - `"idx:byte_offset:media_sequence[:variant]"`(当前)
/// - `"idx:byte_offset"`(旧,media_sequence 视为未知 → `None`)
/// - `"idx"`(更早,byte_offset 视为 0)
///
/// 返回 `(saved_idx, saved_bytes, saved_media_seq)`;无法解析 idx 时返回
/// `(0, 0, None)`(等同于不 resume)。
pub(super) fn parse_resume_checkpoint(s: &str) -> (usize, i64, Option<u64>) {
    let mut parts = s.splitn(4, ':');
    let idx = parts.next().and_then(|p| p.parse().ok());
    let Some(idx) = idx else {
        return (0, 0, None);
    };
    let bytes = parts.next().and_then(|b| b.parse().ok()).unwrap_or(0i64);
    let media_seq = parts.next().and_then(|m| m.parse::<u64>().ok());
    (idx, bytes, media_seq)
}

/// 是否可以沿用磁盘上的前缀续传。`saved_idx` 超过新播放列表段数说明列表
/// 变短/换了变体,前缀无法与新列表对齐,必须放弃。
pub(super) fn resume_is_usable(
    saved_idx: usize,
    saved_bytes: i64,
    file_size: i64,
    segment_count: usize,
    media_seq_changed: bool,
    abandon: bool,
) -> bool {
    saved_idx > 0
        && saved_idx <= segment_count
        && saved_bytes > 0
        && file_size >= saved_bytes
        && !media_seq_changed
        && !abandon
}

/// 换用协商 HTTP/2 的同出口 client(代理 / UA / TLS 策略与任务 client 相同),站点代理
/// 规则的逐请求 client 一并换版本。
///
/// 带浏览器 UA 却只说 HTTP/1.1 的客户端会被 Cloudflare 等反爬判为机器人,播放列表直接
/// 403。默认仍用 HTTP/1.1(每个分片一条连接,不受按连接限速的 CDN 拖慢),只在根播放列表
/// 被 403 时换用;服务端只支持 HTTP/1.1 时 ALPN 照常回落。
pub(super) async fn use_http2_transport(params: &mut DownloadParams) -> Result<(), DownloadError> {
    let proxy = params.proxy_config.clone();
    let ua = params.run_meta.user_agent.clone();
    let tls = params.run_meta.ignore_tls_errors;
    params.client = tokio::task::spawn_blocking(move || {
        crate::client_cache::get(&proxy, &ua, tls, crate::tls::HttpVersion::Any)
    })
    .await
    .map_err(|e| DownloadError::Other(format!("HLS client build task failed: {e}")))??;
    params.spec.egress = params
        .spec
        .egress
        .as_ref()
        .map(|router| Arc::new(router.with_http(crate::tls::HttpVersion::Any)));
    Ok(())
}

/// 进度采样器读取的进度来源。
pub(super) enum ProgressSource {
    /// 点播:两轨已落盘前缀 + 总大小估算。
    Vod(Arc<TaskProgress>),
    /// 直播:两轨已落盘字节;总大小未知(恒 0,与点播首段前同一「未知」语义)。
    Live {
        video: Arc<AtomicI64>,
        audio: Arc<AtomicI64>,
    },
}

/// 视频(及可选独立音轨)进度采样器:每 200ms 上报一次两轨已落盘字节(进度)、总大小
/// 与本次运行的接收字节(测速)。
pub(super) fn spawn_progress_sampler(
    tx: ProgressSender,
    task_id: String,
    meter: SegmentMeter,
    source: ProgressSource,
    limit: u32,
) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(200));
        loop {
            ticker.tick().await;
            let (written, total) = source.sample();
            if tx
                .send(hls_progress(
                    &task_id,
                    &meter,
                    written,
                    total,
                    limit,
                    source.fragments(),
                ))
                .await
                .is_err()
            {
                break;
            }
        }
    }))
}

/// 乱序窗口的共享状态:writer 推进,dispatcher 据此放行新段。
#[derive(Clone, Copy, Debug)]
pub(super) struct WindowState {
    /// 下一个待写盘的段序号。
    next_to_write: usize,
    /// 已下载完成、尚未写盘的字节数。
    buffered: u64,
}

/// 网络并发与按序写盘之间的乱序窗口。
///
/// 段下载完即归还连接许可,数据在这里等待按序写盘;派发只受窗口约束:领先写盘
/// 位置不超过 `max_ahead` 段,且缓冲字节未达按本机内存分档的
/// [`crate::mem_budget::MemoryBudget::hls_reorder_bytes`](在途分段不计入,内存峰值约为
/// 它加上并发数 × 单段大小)。队首段永远
/// 放行:派发严格按序,队首段一定已经派发,预算再满也不会卡住 writer。
pub(super) struct ReorderWindow {
    state: watch::Sender<WindowState>,
    /// 派发位置最多领先写盘位置的段数(也是结果通道容量)。
    pub(super) max_ahead: usize,
    budget: u64,
}

impl AbortOnDrop {
    pub(super) fn abort(&self) {
        self.0.abort();
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl ProgressSource {
    /// `(已落盘字节, 总字节)`;总字节 0 = 未知。
    fn sample(&self) -> (i64, i64) {
        match self {
            Self::Vod(progress) => progress.snapshot(),
            Self::Live { video, audio } => (
                video
                    .load(Ordering::Relaxed)
                    .saturating_add(audio.load(Ordering::Relaxed)),
                0,
            ),
        }
    }

    fn fragments(&self) -> Option<(u64, u64)> {
        match self {
            Self::Vod(progress) => Some(progress.fragments()),
            Self::Live { .. } => None,
        }
    }
}

impl ReorderWindow {
    pub(super) fn new(first_idx: usize, concurrency: usize) -> Self {
        Self {
            state: watch::Sender::new(WindowState {
                next_to_write: first_idx,
                buffered: 0,
            }),
            max_ahead: concurrency
                .max(1)
                .saturating_mul(REORDER_AHEAD_PER_CONNECTION),
            budget: crate::mem_budget::current().hls_reorder_bytes,
        }
    }

    fn admits(&self, state: &WindowState, idx: usize) -> bool {
        idx <= state.next_to_write
            || (idx - state.next_to_write < self.max_ahead && state.buffered < self.budget)
    }

    /// 等到 `idx` 可以派发;窗口已关闭时返回 `false`(发送端随窗口存活,实际不会发生)。
    pub(super) async fn admit(&self, idx: usize) -> bool {
        let mut changes = self.state.subscribe();
        changes
            .wait_for(|state| self.admits(state, idx))
            .await
            .is_ok()
    }

    /// 一段下载完成、进入缓冲。只会收紧窗口,不必唤醒等待者。
    pub(super) fn buffered(&self, bytes: usize) {
        self.state.send_if_modified(|state| {
            state.buffered = state.buffered.saturating_add(bytes as u64);
            false
        });
    }

    /// writer 写完一段:推进写盘位置并释放这段缓冲。
    pub(super) fn written(&self, next_to_write: usize, bytes: usize) {
        self.state.send_modify(|state| {
            state.next_to_write = next_to_write;
            state.buffered = state.buffered.saturating_sub(bytes as u64);
        });
    }
}
