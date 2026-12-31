//! 对端通道：从 [`PeerSource`] 取回已校验的数据块，与 HTTP worker 写同一个临时文件。
//!
//! 对端持有的分段处于 [`SegState::External`]，HTTP 侧的扩容、拆分与拒绝判定都看不到它。
//! 通道失败只把分段退回 `Pending`，不影响任务。来自对端的分段在库里留有标记：
//! 整文件校验不过或无从校验时，只有它们改由源站重新下载。

use super::SegState;
use super::file_sync::FileSyncGate;
use super::report::{SegmentByteCounts, update_seg_state};
use super::split::LiveSegment;
use super::{persist_segment_change, rebuild_seg_states};
use crate::db::Db;
use crate::error::DownloadError;
use crate::job::SegmentProgressInfo;
use crate::logger::log_info;
use crate::peer_source::{PeerFile, PeerQuery, PeerSource};
use crate::speed_limiter::SpeedLimiter;
use crate::temp_file_guard::TempFileGuard;
use futures_util::FutureExt as _;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::task::{Id, JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod tests;

/// 一次领取的上限：对端离开时最多退回这么多。
const CLAIM_BYTES: i64 = 4 * 1024 * 1024;
/// 小于此值不值得领取，留给 HTTP 收尾。
const CLAIM_MIN_BYTES: i64 = 1024 * 1024;
/// 一次读取的大小按对端的速度增减，慢的对端也能在时限内送完一次。
const READ_MIN_BYTES: u64 = 64 * 1024;
const READ_START_BYTES: u64 = 256 * 1024;
const READ_MAX_BYTES: u64 = 1024 * 1024;
const READ_FAST: Duration = Duration::from_secs(1);
const READ_SLOW: Duration = Duration::from_secs(4);
const MAX_LANES: usize = 16;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// 用过的数据源关闭后，至少隔这么久才重新查找。
const REOPEN_GAP: Duration = Duration::from_secs(1);
/// 没有找到时再次查找的间隔，逐次加倍。
const SEARCH_MIN: Duration = Duration::from_secs(60);
const SEARCH_MAX: Duration = Duration::from_secs(900);
/// HTTP 已无事可做时，持有分段超过此时长的通道交还分段。
const STRAGGLER_AFTER: Duration = Duration::from_secs(2);
/// 连续失败这么多次后暂停领取，之后再试；仍然失败时间隔逐次加倍。
const MAX_FAILURES: u32 = if cfg!(test) { 2 } else { 8 };
const REST_MIN: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 30_000 });
const REST_MAX: Duration = Duration::from_secs(300);

pub(super) enum LaneEnd {
    Done,
    /// 分段未完成；已写入的部分落盘并记录在库。
    Released,
    /// 本地写盘或数据库失败。
    Fatal(DownloadError),
}

enum Stop {
    Cancelled,
    Failed,
    Fatal(DownloadError),
}

/// 通道写盘所需的共享状态，与 HTTP worker 相同的一份。
#[derive(Clone)]
pub(super) struct LaneCtx {
    pub(super) task_id: String,
    pub(super) dest: PathBuf,
    pub(super) db: Db,
    pub(super) spawn_gen: i64,
    pub(super) seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    pub(super) byte_counts: Arc<SegmentByteCounts>,
    pub(super) speed_limiter: SpeedLimiter,
    pub(super) sync_gate: FileSyncGate,
    pub(super) cancel: CancellationToken,
    pub(super) temp_file_guard: TempFileGuard,
}

struct Running {
    seg_index: i32,
    cancel: CancellationToken,
    started: Instant,
}

pub(super) struct PeerLanes {
    ctx: LaneCtx,
    source: Option<Arc<dyn PeerSource>>,
    opening: Option<JoinHandle<Option<Arc<dyn PeerFile>>>>,
    file: Option<Arc<dyn PeerFile>>,
    /// 不早于此刻再查找；`None` = 随时可以。
    search_at: Option<Instant>,
    search_pause: Duration,
    /// 查询时的总大小：之后文件变大即停用。
    total: i64,
    /// 含有对端数据的分段，包括之前运行留下的。
    marked: BTreeSet<i32>,
    /// `marked` 的数据属于哪个文件。
    content: String,
    tasks: JoinSet<LaneEnd>,
    running: HashMap<Id, Running>,
    failures: u32,
    /// 不早于此刻再领取；`None` = 随时可以。
    rest_until: Option<Instant>,
    rest: Duration,
}

impl PeerLanes {
    pub(super) fn new(
        ctx: LaneCtx,
        source: Option<Arc<dyn PeerSource>>,
        marked: Vec<(i32, String)>,
    ) -> Self {
        let content = marked.first().map(|(_, content)| content.clone());
        let content = content.unwrap_or_default();
        Self {
            ctx,
            source,
            opening: None,
            file: None,
            search_at: None,
            search_pause: SEARCH_MIN,
            total: 0,
            marked: marked.into_iter().map(|(index, _)| index).collect(),
            content,
            tasks: JoinSet::new(),
            running: HashMap::new(),
            failures: 0,
            rest_until: None,
            rest: REST_MIN,
        }
    }

    fn resting(&self) -> bool {
        self.rest_until.is_some_and(|until| until > Instant::now())
    }

    /// 对端可用：之前的失败不再算数。
    fn recovered(&mut self) {
        self.failures = 0;
        self.rest_until = None;
        self.rest = REST_MIN;
    }

    fn failed(&mut self) {
        self.failures = self.failures.saturating_add(1);
        // 歇过之后只要再失败一次就接着歇；同时结束的几条通道只算一次。
        if self.failures >= MAX_FAILURES && !self.resting() {
            self.rest_until = Some(Instant::now() + self.rest);
            self.rest = (self.rest * 2).min(REST_MAX);
        }
    }

    pub(super) fn busy(&self) -> bool {
        !self.running.is_empty()
    }

    /// 没有数据源或它已经关闭时，在后台查找，之后收取结果。
    pub(super) async fn poll_open(&mut self, query: impl FnOnce() -> Option<PeerQuery>) {
        if self.opening.is_none()
            && self.file.as_ref().is_none_or(|file| file.is_closed())
            && self.search_at.is_none_or(|at| at <= Instant::now())
            && let Some(source) = self.source.clone()
            && let Some(query) = query()
        {
            // 没有强 ETag 就无法确定对端的文件与源站当前版本相同：差异恰好只落在对端
            // 分段时，整文件校验也发现不了。
            let total = i64::try_from(query.total_bytes).unwrap_or(i64::MAX);
            if query.etag.is_empty()
                || query.etag.starts_with("W/")
                || (self.file.is_some() && total != self.total)
            {
                self.source = None;
                return;
            }
            self.total = total;
            self.search_at = Some(Instant::now() + self.search_pause);
            self.search_pause = (self.search_pause * 2).min(SEARCH_MAX);
            self.opening = Some(tokio::spawn(async move { source.open(query).await }));
        }
        if self.opening.as_ref().is_some_and(JoinHandle::is_finished) {
            self.collect_open().await;
        }
    }

    async fn collect_open(&mut self) {
        let Some(opening) = &mut self.opening else {
            return;
        };
        match opening.await {
            Ok(None) => {}
            Ok(Some(file)) => {
                let content = hex(&file.content());
                if self.marked.is_empty() || self.content == content {
                    self.content = content;
                    self.file = Some(file);
                    self.recovered();
                    self.search_at = Some(Instant::now() + REOPEN_GAP);
                    self.search_pause = SEARCH_MIN;
                } else {
                    // 已经写入的只能用原来的核对，两份内容不能混在一起。
                    self.source = None;
                }
            }
            Err(error) => log_info!(
                "[peer] task {} opening the peer source failed: {error:#}",
                self.ctx.task_id
            ),
        }
        self.opening = None;
    }

    /// 让空闲的对端都有分段可取。返回各次切分的 `(新分段, 被收缩的分段)`。
    pub(super) async fn feed(
        &mut self,
        segments: &mut BTreeMap<i32, LiveSegment>,
        next_index: &mut i32,
        total: i64,
        protected: Option<i32>,
    ) -> Result<Vec<(i32, i32)>, DownloadError> {
        let mut claimed = Vec::new();
        while let Some((child, parent)) = self.claim(segments, next_index, total, protected) {
            persist_segment_change(
                &self.ctx.db,
                &self.ctx.task_id,
                segments,
                child,
                Some(parent),
            )
            .await?;
            rebuild_seg_states(segments, &self.ctx.seg_states);
            self.start(child, segments).await?;
            claimed.push((child, parent));
        }
        Ok(claimed)
    }

    fn claim(
        &self,
        segments: &mut BTreeMap<i32, LiveSegment>,
        next_index: &mut i32,
        total: i64,
        protected: Option<i32>,
    ) -> Option<(i32, i32)> {
        let file = self.file.as_ref()?;
        if self.resting()
            || total != self.total
            || self.running.len() >= file.lanes().min(MAX_LANES)
        {
            return None;
        }
        claim_tail(segments, next_index, protected)
    }

    /// 标记分段并开始读取。标记先于任何数据落库，崩溃后仍能认出对端的字节。
    async fn start(
        &mut self,
        seg_index: i32,
        segments: &BTreeMap<i32, LiveSegment>,
    ) -> Result<(), DownloadError> {
        let (Some(file), Some(seg)) = (self.file.clone(), segments.get(&seg_index)) else {
            return Err(DownloadError::Other(format!(
                "peer segment {seg_index} has no source"
            )));
        };
        self.ctx
            .db
            .mark_segment_from_peer(&self.ctx.task_id, seg_index, &self.content)
            .await?;
        self.marked.insert(seg_index);
        let cancel = self.ctx.cancel.child_token();
        let lane = Lane {
            ctx: self.ctx.clone(),
            file,
            total: u64::try_from(self.total).unwrap_or(0),
            seg_index,
            start: seg.start_byte,
            end: seg.end_byte,
            cancel: cancel.clone(),
        };
        let task = self.tasks.spawn(lane.run(seg.downloaded_bytes));
        self.running.insert(
            task.id(),
            Running {
                seg_index,
                cancel,
                started: Instant::now(),
            },
        );
        Ok(())
    }

    /// 通道没有写入任何数据就结束：分段将完全由源站提供。
    pub(super) async fn forget(&mut self, seg_index: i32) -> Result<(), DownloadError> {
        self.ctx
            .db
            .unmark_peer_segments(&self.ctx.task_id, Some(seg_index))
            .await?;
        self.marked.remove(&seg_index);
        Ok(())
    }

    /// 合并相邻且都已完成的对端分段：每次领取只有几兆，不合并时分段数随文件大小增长。
    pub(super) async fn join_neighbours(
        &mut self,
        segments: &mut BTreeMap<i32, LiveSegment>,
        seg_index: i32,
    ) -> Result<(), DownloadError> {
        let mut joined = seg_index;
        while let Some((kept, absorbed)) = self.neighbours(segments, joined) {
            let Some(end) = segments.get(&absorbed).map(|seg| seg.end_byte) else {
                return Ok(());
            };
            self.ctx
                .db
                .join_peer_segments(&self.ctx.task_id, kept, end, absorbed)
                .await?;
            segments.remove(&absorbed);
            self.marked.remove(&absorbed);
            if let Some(seg) = segments.get_mut(&kept) {
                seg.end_byte = end;
                seg.downloaded_bytes = seg.size();
                update_seg_state(&self.ctx.seg_states, kept, seg.downloaded_bytes);
            }
            joined = kept;
        }
        Ok(())
    }

    /// 与 `seg_index` 首尾相接的一对：`(前一个, 后一个)`。
    fn neighbours(
        &self,
        segments: &BTreeMap<i32, LiveSegment>,
        seg_index: i32,
    ) -> Option<(i32, i32)> {
        let finished = |seg: &&LiveSegment| {
            seg.state == SegState::Completed && self.marked.contains(&seg.index)
        };
        let seg = segments.get(&seg_index).filter(finished)?;
        segments.values().filter(finished).find_map(|other| {
            if other.end_byte + 1 == seg.start_byte {
                Some((other.index, seg.index))
            } else if seg.end_byte + 1 == other.start_byte {
                Some((seg.index, other.index))
            } else {
                None
            }
        })
    }

    /// 下一个结束的通道；没有通道时永不返回。可取消。
    pub(super) async fn next(&mut self) -> (i32, LaneEnd) {
        loop {
            let (id, end) = match self.tasks.join_next_with_id().await {
                None => std::future::pending().await,
                Some(Ok(ended)) => ended,
                // 异常退出的通道没有检查点：共享进度可能领先于文件。
                Some(Err(error)) => (
                    error.id(),
                    LaneEnd::Fatal(DownloadError::Other(format!(
                        "peer lane join failed: {error}"
                    ))),
                ),
            };
            let Some(lane) = self.running.remove(&id) else {
                continue;
            };
            match end {
                LaneEnd::Done => self.recovered(),
                LaneEnd::Released if !lane.cancel.is_cancelled() => self.failed(),
                LaneEnd::Released | LaneEnd::Fatal(_) => {}
            }
            return (lane.seg_index, end);
        }
    }

    /// HTTP 已无事可做：让迟迟不结束的通道交还分段，由源站接手剩余部分。
    pub(super) fn release_stragglers(&self) {
        for lane in self.running.values() {
            if lane.started.elapsed() >= STRAGGLER_AFTER {
                lane.cancel.cancel();
            }
        }
    }

    /// 结束全部通道并等它们停止写盘。
    pub(super) async fn stop(&mut self, final_error: &mut Option<DownloadError>) {
        for lane in self.running.values() {
            lane.cancel.cancel();
        }
        while self.busy() {
            if let (_, LaneEnd::Fatal(error)) = self.next().await
                && matches!(final_error, None | Some(DownloadError::Cancelled))
            {
                *final_error = Some(error);
            }
        }
    }

    /// 有对端的数据还没有经过整文件核对。
    pub(super) fn unconfirmed(&self) -> bool {
        !self.marked.is_empty() && self.source.is_some()
    }

    /// 全部分段完成后核对整个文件。不通过时把对端的分段归零并返回
    /// [`DownloadError::PeerContentRejected`]，由调用方只用源站补齐。
    pub(super) async fn settle(
        &mut self,
        total: i64,
        peer_bytes: i64,
        query: impl FnOnce() -> Option<PeerQuery>,
    ) -> Result<(), DownloadError> {
        if self.marked.is_empty() {
            return Ok(());
        }
        let cancel = self.ctx.cancel.clone();
        let accepted = tokio::select! {
            () = cancel.cancelled() => return Err(DownloadError::Cancelled),
            accepted = self.verify(total, peer_bytes, query) => accepted,
        };
        if accepted {
            // 之后暂停、重启或再次校验都不必重新确认。
            self.ctx
                .db
                .unmark_peer_segments(&self.ctx.task_id, None)
                .await?;
            self.marked.clear();
            return Ok(());
        }
        log_info!(
            "[peer] task {} could not confirm the file, {} peer segments go back to the origin",
            self.ctx.task_id,
            self.marked.len()
        );
        self.ctx.db.reset_peer_segments(&self.ctx.task_id).await?;
        Err(DownloadError::PeerContentRejected { total_bytes: total })
    }

    async fn verify(
        &mut self,
        total: i64,
        peer_bytes: i64,
        query: impl FnOnce() -> Option<PeerQuery>,
    ) -> bool {
        if self.file.is_none() {
            self.search_at = None;
            let opened = tokio::time::timeout(OPEN_TIMEOUT, async {
                self.poll_open(query).await;
                self.collect_open().await;
            });
            if opened.await.is_err() {
                return false;
            }
        }
        let Some(file) = self.file.as_ref().filter(|_| self.total == total) else {
            return false;
        };
        let peer_bytes = u64::try_from(peer_bytes).unwrap_or(0);
        match AssertUnwindSafe(file.verify(&self.ctx.dest, peer_bytes))
            .catch_unwind()
            .await
        {
            Ok(Ok(accepted)) => accepted,
            Ok(Err(error)) => {
                log_info!(
                    "[peer] task {} reading the file back failed: {error:#}",
                    self.ctx.task_id
                );
                false
            }
            Err(_) => {
                log_info!("[peer] task {} verification panicked", self.ctx.task_id);
                false
            }
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Drop for PeerLanes {
    fn drop(&mut self) {
        if let Some(opening) = &self.opening {
            opening.abort();
        }
    }
}

/// 剩余最多的分段让出尾部一块，至多一半，使持有它的 HTTP 连接仍有事可做。
pub(super) fn claim_tail(
    segments: &mut BTreeMap<i32, LiveSegment>,
    next_index: &mut i32,
    protected: Option<i32>,
) -> Option<(i32, i32)> {
    let open = segments
        .values()
        .filter(|s| s.state != SegState::Completed)
        .count();
    if open >= crate::segment_advisor::SEGMENT_HARD_CAP as usize {
        return None;
    }
    let parent = segments
        .values_mut()
        .filter(|s| matches!(s.state, SegState::Active | SegState::Pending))
        .filter(|s| Some(s.index) != protected)
        .max_by_key(|s| s.remaining())?;
    let size = (parent.remaining() / 2).min(CLAIM_BYTES);
    if size < CLAIM_MIN_BYTES {
        return None;
    }
    let (parent_index, end) = (parent.index, parent.end_byte);
    let start = end - size + 1;
    parent.end_byte = start - 1;
    let index = *next_index;
    *next_index += 1;
    segments.insert(
        index,
        LiveSegment {
            index,
            start_byte: start,
            end_byte: end,
            downloaded_bytes: 0,
            state: SegState::External,
            rate_bps: None,
        },
    );
    Some((index, parent_index))
}

struct Lane {
    ctx: LaneCtx,
    file: Arc<dyn PeerFile>,
    total: u64,
    seg_index: i32,
    start: i64,
    end: i64,
    cancel: CancellationToken,
}

impl Lane {
    async fn run(self, mut downloaded: i64) -> LaneEnd {
        let _guard = self.ctx.temp_file_guard.clone();
        let mut out = match open_for_write(&self.ctx.dest, self.start + downloaded).await {
            Ok(out) => out,
            Err(error) => return LaneEnd::Fatal(error.into()),
        };
        let stop = self.transfer(&mut out, &mut downloaded).await.err();
        if let Some(Stop::Fatal(error)) = stop {
            return LaneEnd::Fatal(error);
        }
        if let Err(error) = self.checkpoint(&mut out, downloaded).await {
            return LaneEnd::Fatal(error);
        }
        if stop.is_none() {
            LaneEnd::Done
        } else {
            LaneEnd::Released
        }
    }

    async fn transfer(&self, out: &mut tokio::fs::File, downloaded: &mut i64) -> Result<(), Stop> {
        let unit = self.file.block_bytes().max(1);
        let mut size = READ_START_BYTES;
        while self.start + *downloaded <= self.end {
            let position = offset(self.start + *downloaded)?;
            let end = offset(self.end + 1)?;
            // 分段边界不必对齐：读取覆盖它的整块，只写自己的部分。
            let from = position / unit * unit;
            let to = end
                .min(from.saturating_add(size.max(unit)))
                .div_ceil(unit)
                .saturating_mul(unit)
                .min(self.total);
            // 数据源的缺陷同样只算一次读取失败，不能让下载失败。
            let started = Instant::now();
            let read = AssertUnwindSafe(self.file.read(from, to - from)).catch_unwind();
            let reading = tokio::time::timeout(READ_TIMEOUT, read);
            let block = tokio::select! {
                () = self.cancel.cancelled() => return Err(Stop::Cancelled),
                read = reading => match read {
                    Ok(Ok(Ok(block))) => block,
                    Ok(Ok(Err(error))) => {
                        tracing::debug!(task_id = %self.ctx.task_id, %error, "peer read failed");
                        return Err(Stop::Failed);
                    }
                    Ok(Err(_)) | Err(_) => return Err(Stop::Failed),
                },
            };
            size = match started.elapsed() {
                fast if fast < READ_FAST => (size * 2).min(READ_MAX_BYTES),
                slow if slow > READ_SLOW => (size / 2).max(READ_MIN_BYTES),
                _ => size,
            };
            if u64::try_from(block.data().len()) != Ok(to - from) {
                return Err(Stop::Failed);
            }
            let wanted = usize::try_from(position - from)
                .ok()
                .zip(usize::try_from(end.min(to) - from).ok())
                .and_then(|(skip, until)| block.data().get(skip..until))
                .ok_or(Stop::Failed)?;
            self.write(out, wanted, downloaded).await?;
            block.written();
        }
        Ok(())
    }

    async fn write(
        &self,
        out: &mut tokio::fs::File,
        mut data: &[u8],
        downloaded: &mut i64,
    ) -> Result<(), Stop> {
        while !data.is_empty() {
            let allowed = tokio::select! {
                () = self.cancel.cancelled() => return Err(Stop::Cancelled),
                allowed = self.ctx.speed_limiter.consume(data.len() as u64) => allowed,
            };
            let take = usize::try_from(allowed)
                .unwrap_or(usize::MAX)
                .min(data.len());
            let (now, rest) = data.split_at(take);
            out.write_all(now)
                .await
                .map_err(|error| Stop::Fatal(error.into()))?;
            data = rest;
            let written = take as i64;
            *downloaded += written;
            let counts = &self.ctx.byte_counts;
            counts.peer.fetch_add(written, Ordering::Relaxed);
            counts.retained.fetch_add(written, Ordering::Relaxed);
            update_seg_state(&self.ctx.seg_states, self.seg_index, *downloaded);
        }
        Ok(())
    }

    /// 与 HTTP worker 相同的次序：先落盘，再把偏移写进库。
    async fn checkpoint(
        &self,
        out: &mut tokio::fs::File,
        downloaded: i64,
    ) -> Result<(), DownloadError> {
        out.flush().await?;
        self.ctx
            .sync_gate
            .sync_covering(out, Instant::now())
            .await?;
        self.ctx
            .db
            .update_segment_progress_bounded(
                &self.ctx.task_id,
                self.seg_index,
                downloaded,
                self.start,
                self.ctx.spawn_gen,
            )
            .await?;
        Ok(())
    }
}

fn offset(value: i64) -> Result<u64, Stop> {
    u64::try_from(value).map_err(|_| Stop::Failed)
}

async fn open_for_write(path: &Path, position: i64) -> std::io::Result<tokio::fs::File> {
    let position = u64::try_from(position).map_err(std::io::Error::other)?;
    let mut file = tokio::fs::OpenOptions::new().write(true).open(path).await?;
    file.seek(std::io::SeekFrom::Start(position)).await?;
    Ok(file)
}
