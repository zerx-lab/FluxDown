//! 引擎的唯一事件循环：收集 [`DownloadManager`] 的全部内部通道与节拍。
//!
//! 宿主只调用 [`crate::Engine::next`] 与 [`crate::Engine::handle`]。新增内部通道只改这里，
//! 宿主不会再因漏接某个通道而让下载永久挂起。

use std::future::pending;
use std::time::Duration;

use tokio::sync::mpsc::{Receiver, UnboundedReceiver};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval, interval_at, timeout_at};

use crate::bt_seeding::{SEEDING_EVAL_INTERVAL, SEEDING_UPLOAD_SAMPLE_INTERVAL};
use crate::download_manager::FileHashOutcome;
#[cfg(feature = "plugins")]
use crate::download_manager::ResolveOutcome;
#[cfg(feature = "bt")]
use crate::download_manager::{BtMoveOutcome, BtSessionReleased};
use crate::download_manager::{
    DownloadManager, SESSION_STOP_BUDGET, TaskDone, TaskDonePhase, progress_reporter,
};
#[cfg(feature = "plugins")]
use crate::events::PluginRetryEvent;
use crate::file_hash::FileHashError;
use crate::rss::RssEvent;
use crate::task_activity::JournalSink;

const FILE_SCAN_INTERVAL: Duration = Duration::from_secs(300);
const SCHEDULE_INTERVAL: Duration = Duration::from_secs(20);
const RSS_POLL_INTERVAL: Duration = Duration::from_secs(60);
const QUEUE_POSITION_INTERVAL: Duration = Duration::from_millis(250);

/// 停机各步共用的时限。
const WORKER_STOP_BUDGET: Duration = Duration::from_secs(8);
/// 收尾回执写库。
const SETTLE_BUDGET: Duration = Duration::from_secs(3);
/// 落盘各步各用各的时限：进度排不空时，活动日志与速度曲线仍要写成。
const PROGRESS_FLUSH_BUDGET: Duration = Duration::from_secs(2);
const HISTORY_FLUSH_BUDGET: Duration = Duration::from_secs(1);

/// [`crate::Engine::stop`] 的总时限；宿主的等待上限必须大于它。
pub const STOP_BUDGET: Duration = Duration::from_secs(
    WORKER_STOP_BUDGET.as_secs()
        + SETTLE_BUDGET.as_secs()
        + SESSION_STOP_BUDGET.as_secs()
        + PROGRESS_FLUSH_BUDGET.as_secs()
        + 2 * HISTORY_FLUSH_BUDGET.as_secs(),
);

/// 事件循环的运行方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopOptions {
    /// 周期工作：定时计划、RSS 轮询、文件缺失扫描、做种评估与队列位置广播。
    pub periodic: bool,
    /// 失败后自动重试；关闭时任务的首次失败即为终态。
    pub auto_retry: bool,
}

impl LoopOptions {
    /// 常驻服务（daemon）。
    pub const SERVICE: Self = Self {
        periodic: true,
        auto_retry: true,
    };
    /// 下载完即退出的一次性宿主（CLI `--local`）。
    pub const ONE_SHOT: Self = Self {
        periodic: false,
        auto_retry: false,
    };
}

/// [`crate::Engine::next`] 收到的事件，内容只对引擎有意义；必须交给 [`crate::Engine::handle`]。
#[must_use = "未处理的事件会让对应任务停滞"]
pub struct Wake(Signal);

enum Signal {
    Done(TaskDone),
    Retry(String),
    #[cfg(feature = "plugins")]
    Resolve(Box<ResolveOutcome>),
    #[cfg(feature = "plugins")]
    PluginRetry(PluginRetryEvent),
    #[cfg(feature = "bt")]
    BtSessionReleased(BtSessionReleased),
    #[cfg(feature = "bt")]
    StartupMove(Box<BtMoveOutcome>),
    FileHash(FileHashOutcome),
    RelocationSettled(String),
    MissingFiles(Vec<String>),
    RetentionPurge,
    Rss(RssEvent),
    RssPoll,
    FileScan,
    Schedules,
    QueuePositions,
    SeedingEvaluation,
    SeedingUpload,
}

impl Signal {
    fn is_tick(&self) -> bool {
        matches!(
            self,
            Self::RssPoll
                | Self::FileScan
                | Self::Schedules
                | Self::QueuePositions
                | Self::SeedingEvaluation
                | Self::SeedingUpload
        )
    }
}

/// 一轮已收尾的运行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinishedRun {
    pub task_id: String,
    pub generation: u64,
}

/// [`crate::Engine::handle`] 的结果，只含宿主需要的事实。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Handled {
    /// 这次事件是某轮运行的结束回执。
    pub finished: Option<FinishedRun>,
    /// 有实际工作发生，而不是周期节拍。
    pub active: bool,
}

/// [`crate::Engine::stop`] 的结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct StopReport {
    /// 没有按时或成功完成的步骤；为空表示数据已全部落盘。
    pub errors: Vec<String>,
}

struct Ticks {
    file_scan: Interval,
    schedules: Interval,
    rss_poll: Interval,
    seeding: Interval,
    seeding_upload: Interval,
    queue_positions: Interval,
}

impl Ticks {
    fn new() -> Self {
        let every = |mut ticks: Interval, missed| {
            ticks.set_missed_tick_behavior(missed);
            ticks
        };
        let delay = MissedTickBehavior::Delay;
        let skip = MissedTickBehavior::Skip;
        Self {
            file_scan: every(
                interval_at(Instant::now() + FILE_SCAN_INTERVAL, FILE_SCAN_INTERVAL),
                delay,
            ),
            schedules: every(interval(SCHEDULE_INTERVAL), delay),
            rss_poll: every(interval(RSS_POLL_INTERVAL), delay),
            seeding: every(interval(SEEDING_EVAL_INTERVAL), skip),
            seeding_upload: every(interval(SEEDING_UPLOAD_SAMPLE_INTERVAL), skip),
            queue_positions: every(interval(QUEUE_POSITION_INTERVAL), skip),
        }
    }
}

async fn next_tick(ticks: Option<&mut Ticks>) -> Signal {
    let Some(ticks) = ticks else {
        return pending().await;
    };
    tokio::select! {
        _ = ticks.file_scan.tick() => Signal::FileScan,
        _ = ticks.schedules.tick() => Signal::Schedules,
        _ = ticks.rss_poll.tick() => Signal::RssPoll,
        _ = ticks.seeding.tick() => Signal::SeedingEvaluation,
        _ = ticks.seeding_upload.tick() => Signal::SeedingUpload,
        _ = ticks.queue_positions.tick() => Signal::QueuePositions,
    }
}

/// 发送端由 manager 持有，通道不会关闭；真关闭时挂起而不是空转。
async fn receive<T>(receiver: Option<&mut Receiver<T>>) -> T {
    if let Some(receiver) = receiver
        && let Some(value) = receiver.recv().await
    {
        return value;
    }
    pending().await
}

async fn receive_unbounded<T>(receiver: Option<&mut UnboundedReceiver<T>>) -> T {
    if let Some(receiver) = receiver
        && let Some(value) = receiver.recv().await
    {
        return value;
    }
    pending().await
}

#[cfg(feature = "plugins")]
struct PluginSignals {
    resolve: Option<UnboundedReceiver<ResolveOutcome>>,
    retry: Option<UnboundedReceiver<PluginRetryEvent>>,
}

#[cfg(feature = "plugins")]
impl PluginSignals {
    fn take(manager: &mut DownloadManager) -> Self {
        Self {
            resolve: manager.take_resolve_rx(),
            retry: manager.take_plugin_retry_rx(),
        }
    }

    async fn next(&mut self) -> Signal {
        tokio::select! {
            outcome = receive_unbounded(self.resolve.as_mut()) => Signal::Resolve(Box::new(outcome)),
            event = receive_unbounded(self.retry.as_mut()) => Signal::PluginRetry(event),
        }
    }
}

#[cfg(not(feature = "plugins"))]
struct PluginSignals;

#[cfg(not(feature = "plugins"))]
impl PluginSignals {
    fn take(_manager: &mut DownloadManager) -> Self {
        Self
    }

    async fn next(&mut self) -> Signal {
        pending().await
    }
}

#[cfg(feature = "bt")]
struct BtSignals {
    released: Option<UnboundedReceiver<BtSessionReleased>>,
    startup_moves: Option<UnboundedReceiver<BtMoveOutcome>>,
}

#[cfg(feature = "bt")]
impl BtSignals {
    fn take(manager: &mut DownloadManager) -> Self {
        Self {
            released: manager.take_bt_released_rx(),
            startup_moves: manager.take_startup_move_rx(),
        }
    }

    async fn next(&mut self) -> Signal {
        tokio::select! {
            released = receive_unbounded(self.released.as_mut()) => Signal::BtSessionReleased(released),
            outcome = receive_unbounded(self.startup_moves.as_mut()) => Signal::StartupMove(Box::new(outcome)),
        }
    }
}

#[cfg(not(feature = "bt"))]
struct BtSignals;

#[cfg(not(feature = "bt"))]
impl BtSignals {
    fn take(_manager: &mut DownloadManager) -> Self {
        Self
    }

    async fn next(&mut self) -> Signal {
        pending().await
    }
}

pub(crate) struct EventLoop {
    retry: Option<Receiver<String>>,
    plugin: PluginSignals,
    bt: BtSignals,
    file_hash: Option<UnboundedReceiver<FileHashOutcome>>,
    relocation: Option<UnboundedReceiver<String>>,
    missing_files: Option<Receiver<Vec<String>>>,
    retention_purge: Option<Receiver<()>>,
    rss: Option<UnboundedReceiver<RssEvent>>,
    ticks: Option<Ticks>,
    progress: Option<JoinHandle<()>>,
}

impl EventLoop {
    /// 接管 manager 的全部接收端，并启动进度汇报任务。
    pub(crate) fn new(
        manager: &mut DownloadManager,
        journal: &std::sync::Arc<JournalSink>,
    ) -> Self {
        let progress = manager.take_progress_rx().map(|progress| {
            tokio::spawn(progress_reporter(
                progress,
                manager.db().clone(),
                journal.clone(),
            ))
        });
        Self {
            retry: manager.take_retry_rx(),
            plugin: PluginSignals::take(manager),
            bt: BtSignals::take(manager),
            file_hash: manager.take_file_hash_rx(),
            relocation: manager.take_relocation_rx(),
            missing_files: manager.take_missing_cleanup_rx(),
            retention_purge: manager.take_retention_purge_rx(),
            rss: manager.rss.take_event_rx(),
            ticks: None,
            progress,
        }
    }

    pub(crate) fn enable_ticks(&mut self) {
        self.ticks = Some(Ticks::new());
    }

    /// 可安全取消：只等待通道与节拍，不修改引擎状态。
    pub(crate) async fn next(&mut self, manager: &mut DownloadManager) -> Wake {
        // 宿主尚未下发分类路由时不派发；否则到期项会让循环空转。
        let rss_dispatch = manager
            .rss_categories
            .is_some()
            .then(|| manager.rss.next_dispatch())
            .flatten();
        Wake(tokio::select! {
            done = manager.receipts.next() => Signal::Done(done),
            task_id = receive(self.retry.as_mut()) => Signal::Retry(task_id),
            signal = self.plugin.next() => signal,
            signal = self.bt.next() => signal,
            outcome = receive_unbounded(self.file_hash.as_mut()) => Signal::FileHash(outcome),
            task_id = receive_unbounded(self.relocation.as_mut()) => Signal::RelocationSettled(task_id),
            ids = receive(self.missing_files.as_mut()) => Signal::MissingFiles(ids),
            () = receive(self.retention_purge.as_mut()) => Signal::RetentionPurge,
            event = receive_unbounded(self.rss.as_mut()) => Signal::Rss(event),
            () = async {
                match rss_dispatch {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => pending().await,
                }
            } => Signal::RssPoll,
            signal = next_tick(self.ticks.as_mut()) => signal,
        })
    }

    /// 停止全部运行并落盘。已收到的完成回执照常走完成流程，成品不会漏掉通知。
    pub(crate) async fn stop(
        &mut self,
        manager: &mut DownloadManager,
        journal: &JournalSink,
    ) -> StopReport {
        let mut errors = Vec::new();
        self.ticks = None;
        let mut receipts = Vec::new();
        let worker_deadline = Instant::now() + WORKER_STOP_BUDGET;
        let workers = manager.begin_shutdown(worker_deadline).await;
        tokio::pin!(workers);
        loop {
            tokio::select! {
                biased;
                // 回执通道有界：等 worker 时不收，worker 会卡在发送上。
                done = manager.receipts.next() => {
                    // 文件已发布：先记完成，不等其余 worker。系统可能在停机途中强杀进程。
                    let record = manager.record_completion(&done, worker_deadline);
                    record.await;
                    receipts.push(done);
                }
                () = &mut workers => break,
            }
        }
        let settle_deadline = Instant::now() + SETTLE_BUDGET;
        while let Some(done) = manager.receipts.try_next() {
            let record = manager.record_completion(&done, settle_deadline);
            record.await;
            receipts.push(done);
        }
        let settle = async {
            for done in receipts {
                manager.settle_after_shutdown(done).await;
            }
            manager.flush_uncommitted().await
        };
        match timeout_at(settle_deadline, settle).await {
            Ok(true) => {}
            Ok(false) => errors.push("saving the final state of some downloads failed".to_owned()),
            Err(_) => errors.push("saving the final state of downloads timed out".to_owned()),
        }
        if !manager
            .finish_shutdown(Instant::now() + SESSION_STOP_BUDGET)
            .await
        {
            errors.push("stopping the BT session timed out".to_owned());
        }

        if let Some(mut progress) = self.progress.take() {
            match timeout_at(Instant::now() + PROGRESS_FLUSH_BUDGET, &mut progress).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => errors.push(format!("progress reporter failed: {error}")),
                Err(_) => {
                    progress.abort();
                    errors.push("draining progress timed out".to_owned());
                }
            }
        }
        match timeout_at(Instant::now() + HISTORY_FLUSH_BUDGET, journal.flush()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => errors.push(format!("task activity flush failed: {error}")),
            Err(_) => errors.push("task activity flush timed out".to_owned()),
        }
        let deadline = Instant::now() + HISTORY_FLUSH_BUDGET;
        match timeout_at(deadline, manager.db().flush_speed_history()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => errors.push(format!("speed history flush failed: {error:#}")),
            Err(_) => errors.push("speed history flush timed out".to_owned()),
        }
        StopReport { errors }
    }
}

impl Drop for EventLoop {
    /// 引擎未经 [`Self::stop`] 就被丢弃（如写入租约丢失）：进度汇报不得再写库。
    fn drop(&mut self) {
        if let Some(progress) = &self.progress {
            progress.abort();
        }
    }
}

/// 处理一个事件。会写数据库，不能放进 `select!` 的等待条件。
pub(crate) async fn handle(manager: &mut DownloadManager, wake: Wake) -> Handled {
    let Wake(signal) = wake;
    let mut handled = Handled {
        finished: None,
        active: !signal.is_tick(),
    };
    match signal {
        Signal::Done(done) => {
            if matches!(done.phase, TaskDonePhase::Finished(_)) {
                handled.finished = Some(FinishedRun {
                    task_id: done.task_id.clone(),
                    generation: done.generation,
                });
            }
            manager.on_task_done(done).await;
        }
        Signal::Retry(task_id) => {
            if manager.is_task_in_error(&task_id).await {
                manager.resume_task_auto(&task_id).await;
            }
        }
        #[cfg(feature = "plugins")]
        Signal::Resolve(outcome) => manager.on_resolve_ready(*outcome).await,
        #[cfg(feature = "plugins")]
        Signal::PluginRetry(event) => manager.handle_plugin_retry_event(event).await,
        #[cfg(feature = "bt")]
        Signal::BtSessionReleased(released) => manager.finish_bt_rebuild(released).await,
        #[cfg(feature = "bt")]
        Signal::StartupMove(outcome) => manager.finish_startup_move(*outcome).await,
        Signal::FileHash(outcome) => {
            let task_id = outcome.task_id().to_owned();
            if let Err(error) = manager.commit_file_hash(outcome).await {
                log_auto_file_hash_error(&task_id, &error);
            }
        }
        Signal::RelocationSettled(task_id) => manager.on_relocation_settled(&task_id).await,
        Signal::MissingFiles(ids) => remove_missing_tasks(manager, &ids).await,
        Signal::RetentionPurge => manager.purge_requested_completed_records().await,
        Signal::Rss(event) => manager.on_rss_event(event).await,
        Signal::RssPoll => manager.tick_rss_sources(),
        Signal::FileScan => {
            // 完全空闲且 idle_file_scan 关闭时跳过，避免周期性唤醒 NAS 硬盘。
            if manager.should_run_idle_scan() {
                manager.spawn_file_scan();
            }
        }
        Signal::Schedules => {
            manager.tick_queue_schedules().await;
            manager.tick_task_schedules().await;
        }
        Signal::QueuePositions => manager.flush_queue_positions(),
        Signal::SeedingEvaluation => manager.tick_seeding_evaluation().await,
        Signal::SeedingUpload => manager.tick_seeding_upload().await,
    }
    handled
}

async fn remove_missing_tasks(manager: &mut DownloadManager, ids: &[String]) {
    let db = manager.db();
    let (mut ids, moving) = match tokio::try_join!(
        db.unexpectedly_missing_task_ids(ids),
        db.unfinished_move_ids()
    ) {
        Ok(found) => found,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "rechecking missing task files failed");
            return;
        }
    };
    // 改目录没收拾完的任务要留着：删掉记录就再也找不到旧位置的文件。
    ids.retain(|id| !moving.contains(id));
    match manager.delete_tasks_batch(&ids, false).await {
        Ok(outcome) if outcome.failed > 0 || outcome.shared_outputs_failed > 0 => tracing::warn!(
            deleted = outcome.deleted,
            kept = outcome.failed,
            shared_outputs_failed = outcome.shared_outputs_failed,
            "removing tasks whose files vanished was incomplete"
        ),
        Ok(_) => {}
        Err(error) => tracing::warn!(
            error = %format!("{error:#}"),
            "removing tasks whose files vanished failed"
        ),
    }
}

/// 自动哈希没有调用方等待：任务在计算期间被删除 / 重新下载、产物是目录属正常，只记调试日志。
fn log_auto_file_hash_error(task_id: &str, error: &FileHashError) {
    match error {
        FileHashError::Stale
        | FileHashError::Cancelled
        | FileHashError::NotFound
        | FileHashError::NotEligible => {
            tracing::debug!(task_id, %error, "auto file hash discarded");
        }
        FileHashError::Busy | FileHashError::InvalidExpectedHash(_) | FileHashError::Failed(_) => {
            tracing::warn!(task_id, %error, "auto file hash failed");
        }
    }
}
