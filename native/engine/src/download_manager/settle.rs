//! 一轮运行的收尾：写终态、发终态帧、恢复挂起的请求、自动重试与完成通知。
//!
//! 下载收尾只在这里写状态 3 / 4。worker 交回 [`WorkerOutcome`]，世代对不上的回执不写库。

use std::time::Duration;

use super::AutoFailoverTarget;
use super::CANCELLED_ERROR_MESSAGE;
use super::CancellationToken;
use super::DownloadManager;
use super::DownloadProtocol;
use super::EngineEvent;
use super::FrameSource;
use super::JoinHandle;
#[cfg(feature = "plugins")]
use super::PLUGIN_FAILURE_DIAGNOSTIC_DELAY;
#[cfg(feature = "plugins")]
use super::PluginRetryEvent;
use super::ProgressUpdate;
use super::ProxyMode;
#[cfg(feature = "bt")]
use super::SEEDING_STATUS_ACTIVE;
#[cfg(feature = "bt")]
use super::SEEDING_STATUS_QUEUED;
use super::TaskDone;
use super::TaskDonePhase;
use super::TaskInfo;
use super::auto_failover_target;
#[cfg(feature = "bt")]
use super::bt_downloader;
use super::download_failure_reason;
#[cfg(feature = "plugins")]
use super::extract_http_status;
use super::is_bt_url;
use super::is_ed2k_url;
use super::is_retriable_error;
use super::log_info;
use super::log_terminal_task_failure;
use super::log_warn;
use super::persist_task_failure;
use super::requires_manual_resume;
use super::run_registry::StoppingRun;
use super::send_task_done;
use super::task_target_path;
use crate::downloader::outcome::{self, AfterCommit, WorkerOutcome};
use crate::error::DbError;

/// 终态写库失败后的重试次数，间隔按指数退避。
const MAX_COMMIT_RETRIES: u32 = 3;
const COMMIT_RETRY_BASE: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 2000 });

/// 暂停收尾的结论（见 [`DownloadManager::finish_pending_pause`]）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct PauseSettled {
    /// 暂停之后 worker 仍正常完成。
    pub(super) completed: bool,
    /// 暂停期间到达的恢复请求现在可以执行。
    pub(super) resume: bool,
}

/// 写库失败、等待重试的终态。
pub(super) struct Uncommitted {
    generation: u64,
    outcome: WorkerOutcome,
    /// 已经失败的次数。
    attempt: u32,
    /// 完成前已被要求停止时，是否还挂着恢复请求。
    resume_requested: Option<bool>,
    /// 暂停直播录制时没能保存成品：库里已是暂停，仍要写成失败，且不自动重试。
    unsaved_recording: bool,
    /// 终态已写进库，只差收尾：完成 / 失败通知、自动重试。
    recorded: bool,
    /// 落成暂停后要发 `task.paused`。
    notify: bool,
    /// 暂停可能已写进库，但读不出任务行、还没发过暂停帧。
    unannounced: bool,
}

impl Uncommitted {
    /// 应落为暂停的结果：用户取消了选择，或失败在等待期间被暂停（写成失败又会自动重试）。
    pub(super) fn settles_paused(&self) -> bool {
        match &self.outcome {
            WorkerOutcome::Cancelled => true,
            #[cfg(feature = "bt")]
            WorkerOutcome::SelectionCancelled => true,
            WorkerOutcome::Failed(_) => {
                self.resume_requested == Some(false) && !self.unsaved_recording
            }
            _ => false,
        }
    }
}

impl DownloadManager {
    pub(super) async fn handle_task_done(&mut self, done: TaskDone) {
        let TaskDone {
            task_id,
            generation,
            phase,
        } = done;
        let task_id = task_id.as_str();
        match phase {
            #[cfg(all(feature = "bt", feature = "plugins"))]
            TaskDonePhase::BtArchiveWorkReady => {
                self.commit_bt_archive_work(task_id).await;
                self.maybe_release_bt_session().await;
            }
            TaskDonePhase::AwaitingDecision => self.on_decision_pending(task_id, generation).await,
            TaskDonePhase::DecisionReady(choice) => {
                self.on_decision_ready(task_id, generation, choice).await;
            }
            TaskDonePhase::ReuseCandidate(candidate) => {
                let committed = self
                    .commit_content_reuse(task_id, generation, &candidate)
                    .await;
                candidate.respond(committed);
            }
            #[cfg(feature = "bt")]
            TaskDonePhase::BtRuleDecision(decision) => {
                self.commit_bt_rule(task_id, generation, &decision).await;
            }
            TaskDonePhase::RetryCommit => self.retry_commit(task_id, generation).await,
            TaskDonePhase::Finished(outcome) => self.settle(task_id, generation, outcome).await,
        }
    }

    pub(super) async fn settle(&mut self, task_id: &str, generation: u64, outcome: WorkerOutcome) {
        let active = self.runs.retire_active(task_id, generation).is_some();
        // A user pause removes the active entry immediately so another task can
        // use the freed slot, but its downloader may still be flushing. Only
        // the matching TaskDone may publish the final paused frame or release a
        // resume request that arrived during that flush window.
        let stopping = if active {
            None
        } else {
            self.runs.retire_stopping(task_id, generation)
        };
        let current = active || stopping.is_some();
        let finished = matches!(
            outcome,
            WorkerOutcome::Completed(_) | WorkerOutcome::Committed(_)
        );
        let unsaved_recording = matches!(outcome, WorkerOutcome::Failed(_))
            && stopping.as_ref().is_some_and(StoppingRun::reports_failure);
        #[cfg(feature = "bt")]
        let duplicate_of = match &outcome {
            WorkerOutcome::Duplicate { owner_id } if current => Some(owner_id.clone()),
            _ => None,
        };
        if current {
            self.release_limiter(task_id);
            #[cfg(feature = "bt")]
            if self
                .bt_selection_ready
                .get(task_id)
                .is_some_and(|(owner, _)| *owner == generation)
            {
                self.bt_selection_ready.remove(task_id);
            }
            if let Some(run) = &stopping {
                self.commit_stopped(task_id, run, outcome).await;
            } else {
                self.commit_active(task_id, generation, outcome).await;
            }
        }
        // Boost 模式：优先任务完成后自动恢复其他任务。仅在世代匹配时触发，防止旧 spawn
        // 发来的 stale TaskDone 误将仍在运行的新 spawn 的 Boost 状态清除。
        if active && self.priority_task_id.as_deref() == Some(task_id) {
            // 本任务可能马上排程重试，它的队列此刻不算清空；收尾时统一重算。
            let held = std::mem::replace(&mut self.queue.occupancy_held, true);
            self.clear_priority().await;
            self.queue.occupancy_held = held;
        }
        #[cfg(feature = "bt")]
        if let Some(owner_id) = duplicate_of {
            self.remove_duplicate_task(task_id, owner_id).await;
            self.drain_queue().await;
            return;
        }
        let resume_requested = stopping.as_ref().map(|pending| pending.resume_requested);
        // 暂停后完成、但状态 3 还没写成：此时发暂停帧会挡掉补写的完成帧，恢复则会重下成品。
        // 等着落成暂停的不在此列：暂停多半在点击时已写成，照常发暂停帧。
        if resume_requested.is_some()
            && let Some(pending) = self
                .uncommitted
                .get_mut(task_id)
                .filter(|pending| !pending.settles_paused())
        {
            pending.resume_requested = resume_requested;
            self.drain_queue().await;
            self.finish_settle().await;
            return;
        }
        let PauseSettled { completed, resume } = match stopping {
            Some(pending) => self.finish_pending_pause(task_id, &pending, finished).await,
            None => PauseSettled::default(),
        };

        // 先处理飞行期间到达的 resume 请求：内部「暂停 + 立即恢复」流程（改分段数 /
        // 重新下载）不在暂停时 drain，槽位必须先归还给它，否则会被排队头部抢走。
        // 用户暂停的槽位在暂停时已 drain，此处 resume 会照常受容量门控。
        if resume {
            self.resume_task_inner(task_id).await;
        }
        self.drain_queue().await;

        // 暂停之后仍正常完成的（直播录制「暂停即保存」、取消到达前已定稿）走同一完成收尾。
        // 结果还没写进库的由 [`Self::retry_commit`] 收尾，这里不能顶掉它的登记。
        let announced = (active || completed)
            && !self.uncommitted.contains_key(task_id)
            && self
                .after_terminal(task_id, generation, 0, resume_requested)
                .await;
        if unsaved_recording {
            self.announce_failure(task_id).await;
        } else if completed {
            if announced {
                self.settle_seeding(task_id, resume_requested).await;
            }
        } else if active && self.runs.is_closed() {
            // 停机的取消让 worker 当成用户暂停、没有登记做种：下次启动续上。
            self.settle_seeding(task_id, Some(true)).await;
        }
        self.finish_settle().await;
    }

    #[cfg(not(feature = "bt"))]
    async fn settle_seeding(&mut self, _task_id: &str, _resume_requested: Option<bool>) {}

    /// 被要求停止之后仍然完成，或完成状态稍后才补写成：做种与否取决于当时为什么停。
    #[cfg(feature = "bt")]
    pub(super) async fn settle_seeding(&mut self, task_id: &str, resume_requested: Option<bool>) {
        let Some(resume) = resume_requested else {
            // 没有被停过，但补写期间会话可能已重建或释放：库里还不是完成态，那时没有接回它。
            self.remount_orphan_seeder(task_id).await;
            return;
        };
        // 改属性或搬移打断的登记在 `edit_resumes`，用户暂停会先撤下；Boost 让位的同理。
        let relocating = self.edit_resumes.contains_key(task_id);
        let yielded = self.auto_paused_ids.iter().any(|id| id == task_id);
        if !(resume || relocating || yielded) {
            self.stop_seeding_after_pause(task_id).await;
        } else if self.runs.is_closed() {
            // 停机中不再挂载：写成排队，下次启动续上。
            if self.seeds_after_completion(task_id).await.is_some() {
                self.mark_pending_reseed(&[task_id.to_owned()]).await;
            }
        } else if resume || !(relocating || self.edit_jobs.is_running(task_id)) {
            // 不是用户要停：worker 当成用户暂停没有登记做种，在这里接回。
            self.seed_after_reconnect(task_id).await;
        }
        // 其余由改属性或搬移的收尾接回。
    }

    async fn finish_settle(&mut self) {
        self.sync_queue_occupancy();
        self.maybe_wal_checkpoint().await;
        #[cfg(feature = "bt")]
        self.maybe_release_bt_session().await;
    }

    /// 暂停到达时文件已发布、做种已登记：用户要的是停下，做种随之停止。
    #[cfg(feature = "bt")]
    async fn stop_seeding_after_pause(&mut self, task_id: &str) {
        // 改属性期间：停还是接回由编辑收尾决定，见 [`Self::abandon_task_edit`]。
        if self.edit_jobs.is_running(task_id) {
            return;
        }
        if let Ok(Some(task)) = self.db.load_task_by_id(task_id).await
            && matches!(
                task.seeding_status,
                SEEDING_STATUS_ACTIVE | SEEDING_STATUS_QUEUED
            )
        {
            self.pause_task_silent(task_id).await;
        }
    }

    #[cfg(feature = "bt")]
    pub(super) async fn seed_after_reconnect(&mut self, task_id: &str) {
        if self.unpause_registered_seeder(task_id).await {
            return;
        }
        if let Some(task) = self.seeds_after_completion(task_id).await
            && !self.try_resume_seeding(task_id, &task).await
        {
            // worker 赶在会话关停前登记了做种，登记随旧会话一起没了。
            self.remount_orphan_seeder(task_id).await;
        }
    }

    /// worker 已登记做种、随后的「暂停 + 恢复」只暂停了种子：解除暂停，否则显示做种却不上传。
    /// 返回当前会话是否登记着它。
    #[cfg(feature = "bt")]
    async fn unpause_registered_seeder(&mut self, task_id: &str) -> bool {
        let Some(bt) = self.bt_session.clone() else {
            return false;
        };
        if !bt.seeding_manager().is_seeding(task_id).await {
            return false;
        }
        let message = match bt.resume_task(task_id).await {
            Ok(Some(_)) => return true,
            Ok(None) => "BT seeding resume lost its handle".to_owned(),
            Err(error) => format!("could not start seeding: {error:#}"),
        };
        log_warn!("[manager] task {task_id} {message}");
        if let Err(error) =
            super::seeding::rollback_seeding_registration(&bt, &self.db, task_id).await
        {
            crate::logger::report_error("download-manager", "roll back seeding", &error);
        }
        let stopped = crate::bt_seeding::SeedingStopReason::UserStopped.as_i32();
        if let Err(error) = self
            .db
            .update_task_seeding_status(task_id, stopped, &message)
            .await
        {
            crate::logger::report_error("download-manager", "persist seeding state", &error);
        }
        self.emit_progress_from_db(task_id, 3, stopped, &message, 0)
            .await;
        true
    }

    /// 已完成且应当自动做种的 BT 任务。
    #[cfg(feature = "bt")]
    async fn seeds_after_completion(&self, task_id: &str) -> Option<TaskInfo> {
        if !self.bt_config.enabled || !self.seed_on_completion().await {
            return None;
        }
        match self.db.load_task_by_id(task_id).await {
            Ok(task) => task.filter(|task| task.status == 3 && is_bt_url(&task.url)),
            Err(error) => {
                crate::logger::report_error("download-manager", "load finished task", &error);
                None
            }
        }
    }

    /// 仍在运行的一轮结束。
    async fn commit_active(&mut self, task_id: &str, generation: u64, outcome: WorkerOutcome) {
        let parked = match &outcome {
            WorkerOutcome::Cancelled => {
                // 暂停、删除与停机都会先撤下登记；任务行已不在运行态说明它另有归宿。
                let parked = self
                    .park_running_task(task_id, generation, outcome, 0)
                    .await;
                if parked {
                    log_warn!("[manager] task {task_id} stopped without being paused");
                }
                parked
            }
            #[cfg(feature = "bt")]
            WorkerOutcome::SelectionCancelled => {
                self.park_running_task(task_id, generation, outcome, 0)
                    .await
            }
            _ => {
                self.commit_outcome(task_id, generation, outcome, 0).await;
                return;
            }
        };
        if parked {
            self.emit_progress_from_db(task_id, 2, 0, "", 0).await;
        }
    }

    /// 已被要求暂停的一轮结束：成品照常提交，其余结果都落在暂停。
    async fn commit_stopped(&mut self, task_id: &str, run: &StoppingRun, outcome: WorkerOutcome) {
        match &outcome {
            WorkerOutcome::Completed(_) | WorkerOutcome::Committed(_) => {
                self.commit_outcome(task_id, run.generation, outcome, 0)
                    .await;
            }
            WorkerOutcome::Failed(_) if run.reports_failure() => {
                self.commit_outcome(task_id, run.generation, outcome, 0)
                    .await;
                if let Some(pending) = self.uncommitted.get_mut(task_id) {
                    pending.unsaved_recording = true;
                }
            }
            WorkerOutcome::Failed(failure) => {
                tracing::debug!(
                    task_id,
                    reason = %download_failure_reason(&failure.message),
                    "worker failed while pausing"
                );
                self.park_stopped_task(task_id, run).await;
            }
            WorkerOutcome::Cancelled => self.park_stopped_task(task_id, run).await,
            #[cfg(feature = "bt")]
            WorkerOutcome::SelectionCancelled => self.park_stopped_task(task_id, run).await,
            #[cfg(feature = "bt")]
            WorkerOutcome::Duplicate { .. } => {}
        }
    }

    async fn park_stopped_task(&mut self, task_id: &str, run: &StoppingRun) {
        self.park_running_task(task_id, run.generation, WorkerOutcome::Cancelled, 0)
            .await;
        // 马上要恢复的不必等暂停写成。
        if run.resume_requested {
            self.uncommitted.remove(task_id);
        } else if let Some(pending) = self.uncommitted.get_mut(task_id) {
            pending.notify = run.notify;
        }
    }

    /// 仍处于运行态的任务行转为暂停；返回是否改动。写库失败由定时器有限重试，否则任务停在
    /// 「准备中」却没有 worker。
    async fn park_running_task(
        &mut self,
        task_id: &str,
        generation: u64,
        outcome: WorkerOutcome,
        attempt: u32,
    ) -> bool {
        match self.db.park_running_task(task_id).await {
            Ok(parked) => parked,
            Err(error) => {
                crate::logger::report_error("download-manager", "pause stopped task", &error);
                if attempt < MAX_COMMIT_RETRIES {
                    self.defer_commit(task_id, generation, outcome, attempt);
                }
                false
            }
        }
    }

    /// 没有 worker、也没有登记的任务暂时写不进暂停：稍后补写。
    pub(super) fn defer_pause(&mut self, task_id: &str, notify: bool) {
        // 没有对应的一轮运行；真实世代从 1 起。
        self.defer_commit(task_id, 0, WorkerOutcome::Cancelled, 0);
        if let Some(pending) = self.uncommitted.get_mut(task_id) {
            pending.notify = notify;
        }
    }

    /// 等着落成暂停的任务已由别处写成：撤下登记，返回是否还欠一次 `task.paused`。
    pub(super) fn take_pause_notice(&mut self, task_id: &str) -> bool {
        self.uncommitted
            .remove(task_id)
            .is_some_and(|pending| pending.notify)
    }

    /// 仍等着落成暂停时又被暂停：通知由补写发，只发一次。返回是否有这样的登记。
    pub(super) fn await_deferred_pause(&mut self, task_id: &str, notify: bool) -> bool {
        let Some(pending) = self
            .uncommitted
            .get_mut(task_id)
            .filter(|pending| pending.settles_paused())
        else {
            return false;
        };
        pending.notify |= notify;
        true
    }

    /// 登记等待补写的结果，退避后经 [`TaskDonePhase::RetryCommit`] 再试。
    fn defer_commit(
        &mut self,
        task_id: &str,
        generation: u64,
        outcome: WorkerOutcome,
        attempt: u32,
    ) {
        self.uncommitted.insert(
            task_id.to_owned(),
            Uncommitted {
                generation,
                outcome,
                attempt: attempt + 1,
                resume_requested: None,
                unsaved_recording: false,
                recorded: false,
                notify: false,
                unannounced: false,
            },
        );
        let done_tx = self.done_tx.clone();
        let task_id = task_id.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(COMMIT_RETRY_BASE * (1 << attempt)).await;
            send_task_done(
                &done_tx,
                TaskDone {
                    task_id,
                    generation,
                    phase: TaskDonePhase::RetryCommit,
                },
            )
            .await;
        });
    }

    /// 写终态并发布终态帧。写库失败时登记与槽位照常释放，由定时器有限重试。
    async fn commit_outcome(
        &mut self,
        task_id: &str,
        generation: u64,
        outcome: WorkerOutcome,
        attempt: u32,
    ) {
        if let Err(error) = outcome.persist(&self.db, task_id).await {
            crate::logger::report_error("download-manager", "persist terminal status", &error);
            if attempt >= MAX_COMMIT_RETRIES {
                // 不把任务留在运行态：退而记为失败，用户可以重试。
                let message = match outcome {
                    WorkerOutcome::Failed(failure) => failure.message,
                    _ => format!(
                        "{}{error}",
                        crate::net_failure::COMPLETION_NOT_RECORDED_PREFIX
                    ),
                };
                persist_task_failure(
                    task_id,
                    message,
                    &self.db,
                    &self.progress_tx.bound(FrameSource::RunEnd(generation)),
                )
                .await;
                return;
            }
            self.defer_commit(task_id, generation, outcome, attempt);
            return;
        }
        self.publish_outcome(task_id, generation, outcome).await;
    }

    /// 终态已落库：发布终态帧，再开始清理。
    async fn publish_outcome(&mut self, task_id: &str, generation: u64, outcome: WorkerOutcome) {
        let (frame, mut after_commit) = outcome.into_frame(&self.db, task_id).await;
        // 录制的交付核对要求成品身份原样：来源标记、插件 onDone 都在本函数返回后启动，
        // 必须等它做完，不能放到后台。
        if after_commit
            .as_ref()
            .is_some_and(AfterCommit::runs_before_notify)
            && let Some(cleanup) = after_commit.take()
        {
            cleanup.run().await;
        }
        if let Some(mut frame) = frame {
            // 回执排队期间做种可能已被限制停下：以库为准。
            if frame.seeding_status != 0
                && let Ok(Some(task)) = self.db.load_task_by_id(task_id).await
            {
                frame.seeding_status = task.seeding_status;
                frame.seeding_message = task.seeding_message;
            }
            let ending = self.progress_tx.bound(FrameSource::RunEnd(generation));
            outcome::publish(&ending, *frame).await;
        }
        if let Some(cleanup) = after_commit {
            self.spawn_after_commit(task_id, cleanup);
        }
    }

    /// 用户在完成状态等待补写时暂停：补写成功后做种随之停止，不得按先前的恢复请求接回。
    pub(super) fn stop_uncommitted(&mut self, task_id: &str) {
        if let Some(pending) = self.uncommitted.get_mut(task_id) {
            pending.resume_requested = Some(false);
        }
    }

    /// 成品已发布、只差写状态 3：恢复不重下，只撤销先前的暂停。重新下载先经
    /// [`Self::forget`] 作废旧结果，不会被这里拦下。
    pub(super) fn resume_uncommitted(&mut self, task_id: &str) -> bool {
        let Some(pending) = self.uncommitted.get_mut(task_id).filter(|pending| {
            matches!(
                pending.outcome,
                WorkerOutcome::Completed(_) | WorkerOutcome::Committed(_)
            )
        }) else {
            return false;
        };
        if pending.resume_requested.is_some() {
            pending.resume_requested = Some(true);
        }
        // 终态已写成的按库里的状态照常恢复。
        !pending.recorded
    }

    /// 「全部暂停」：等待补写的任务不在运行登记里，库里也可能已是暂停态，按状态收集不到。
    pub(super) fn stop_all_uncommitted(&mut self) {
        for pending in self.uncommitted.values_mut() {
            pending.resume_requested = Some(false);
        }
    }

    /// 停止队列时要一并停下、却不在运行登记里的任务：改属性后等着恢复的，以及等待补写的
    /// （失败的会自动重试，挂着恢复请求的会接回做种）。已完成的不算，改属性期间请求做种的
    /// 也一样：停止队列不影响已完成任务。
    pub(super) async fn unregistered_in_queue(&self, queue_id: &str) -> Vec<String> {
        let ids: Vec<String> = self
            .uncommitted
            .iter()
            .filter(|(_, pending)| {
                pending.resume_requested == Some(true)
                    || pending.recorded
                    || matches!(pending.outcome, WorkerOutcome::Failed(_))
            })
            .map(|(id, _)| id)
            .chain(self.edit_resumes.keys())
            .cloned()
            .collect();
        if ids.is_empty() {
            return ids;
        }
        match self.db.load_tasks_by_ids(&ids).await {
            Ok(tasks) => tasks
                .into_iter()
                .filter(|task| task.queue_id == queue_id && task.status != 3)
                .map(|task| task.task_id)
                .collect(),
            Err(error) => {
                crate::logger::report_error("download-manager", "load tasks to stop", &error);
                Vec::new()
            }
        }
    }

    /// 失败还没写进库、其间已被暂停的任务：库里可能仍是运行态，「全部开始」与启动队列按状态
    /// 收集不到它。
    pub(super) async fn paused_uncommitted_failures(&self) -> Vec<TaskInfo> {
        let ids: Vec<String> = self
            .uncommitted
            .iter()
            .filter(|(_, pending)| pending.settles_paused())
            .map(|(id, _)| id.clone())
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        match self.db.load_tasks_by_ids(&ids).await {
            Ok(tasks) => tasks,
            Err(error) => {
                crate::logger::report_error("download-manager", "load paused failures", &error);
                Vec::new()
            }
        }
    }

    async fn retry_commit(&mut self, task_id: &str, generation: u64) {
        // 其间已重新起跑：这份结果作废。
        if self
            .uncommitted
            .get(task_id)
            .is_none_or(|pending| pending.generation != generation)
        {
            return;
        }
        let Some(pending) = self.uncommitted.remove(task_id) else {
            return;
        };
        if !self.accepts_uncommitted(task_id, &pending).await {
            return;
        }
        if pending.settles_paused() {
            let parked = self
                .park_running_task(task_id, generation, pending.outcome, pending.attempt)
                .await;
            if let Some(again) = self.uncommitted.get_mut(task_id) {
                again.resume_requested = pending.resume_requested;
                again.notify = pending.notify;
                again.unannounced = pending.unannounced;
                return;
            }
            if parked || pending.unannounced {
                self.emit_progress_from_db(task_id, 2, 0, "", 0).await;
                if pending.notify {
                    self.emit_paused_webhook(task_id).await;
                }
            }
            self.finish_settle().await;
            return;
        }
        self.commit_outcome(task_id, generation, pending.outcome, pending.attempt)
            .await;
        if let Some(again) = self.uncommitted.get_mut(task_id) {
            again.resume_requested = pending.resume_requested;
            again.unsaved_recording = pending.unsaved_recording;
            return;
        }
        if pending.unsaved_recording {
            self.announce_failure(task_id).await;
            self.finish_settle().await;
            return;
        }
        if self
            .after_terminal(
                task_id,
                generation,
                pending.attempt,
                pending.resume_requested,
            )
            .await
        {
            self.settle_seeding(task_id, pending.resume_requested).await;
        }
        self.finish_settle().await;
    }

    /// 任务行还在，且没有在等待期间另有归宿；成品总是要记上。
    async fn accepts_uncommitted(&self, task_id: &str, pending: &Uncommitted) -> bool {
        match self.db.load_task_by_id(task_id).await {
            Ok(None) => false,
            // 失败后被暂停的不再收尾，否则又会自动重试。
            Ok(Some(task)) if pending.recorded => {
                task.status == 3 || (task.status == 4 && pending.resume_requested != Some(false))
            }
            Ok(Some(task)) => {
                matches!(task.status, 0 | 1 | 5)
                    || (task.status == 2 && (pending.unsaved_recording || pending.unannounced))
                    || matches!(
                        pending.outcome,
                        WorkerOutcome::Completed(_) | WorkerOutcome::Committed(_)
                    )
            }
            Err(_) => true,
        }
    }

    /// 停机：定时器不会再触发，立即补写仍未落库的终态。返回是否全部写成。
    pub(crate) async fn flush_uncommitted(&mut self) -> bool {
        let mut saved = true;
        for (task_id, pending) in std::mem::take(&mut self.uncommitted) {
            if !self.accepts_uncommitted(&task_id, &pending).await {
                continue;
            }
            if pending.settles_paused() {
                if let Err(error) = self.db.park_running_task(&task_id).await {
                    crate::logger::report_error("download-manager", "pause stopped task", &error);
                    saved = false;
                }
                continue;
            }
            if let Err(error) = pending.outcome.persist(&self.db, &task_id).await {
                crate::logger::report_error(
                    "download-manager",
                    "persist terminal status during shutdown",
                    &error,
                );
                saved = false;
                continue;
            }
            if pending.unsaved_recording {
                self.announce_failure(&task_id).await;
            }
            if matches!(
                pending.outcome,
                WorkerOutcome::Completed(_) | WorkerOutcome::Committed(_)
            ) {
                self.publish_outcome(&task_id, pending.generation, pending.outcome)
                    .await;
                self.after_terminal(
                    &task_id,
                    pending.generation,
                    pending.attempt,
                    pending.resume_requested,
                )
                .await;
                self.settle_seeding(&task_id, pending.resume_requested)
                    .await;
            }
        }
        saved
    }

    /// worker 已退出、完成回执还没处理：先写状态 3 并发布终态帧。删除据此认领成品；没删成时
    /// 其余收尾仍由那份回执（或补写定时器）执行。
    ///
    /// # Errors
    /// 写库失败；回执保持原样，照常处理。
    pub(super) async fn commit_queued_completion(&mut self, task_id: &str) -> Result<(), DbError> {
        if let Some(pending) = self.uncommitted.get_mut(task_id)
            && matches!(pending.outcome, WorkerOutcome::Completed(_))
        {
            pending.outcome.persist(&self.db, task_id).await?;
            let generation = pending.generation;
            let outcome = std::mem::replace(&mut pending.outcome, WorkerOutcome::Committed(None));
            self.publish_outcome(task_id, generation, outcome).await;
        }
        let Some(generation) = self.runs.generation(task_id) else {
            return Ok(());
        };
        let Some(outcome) = self
            .receipts
            .finished_mut(task_id, generation)
            .filter(|outcome| matches!(outcome, WorkerOutcome::Completed(_)))
        else {
            return Ok(());
        };
        outcome.persist(&self.db, task_id).await?;
        let outcome = std::mem::replace(outcome, WorkerOutcome::Committed(None));
        self.publish_outcome(task_id, generation, outcome).await;
        Ok(())
    }

    /// 状态 3 之后的清理在后台做；同一任务重新起跑、归档或搬移前会等它结束。
    pub(super) fn spawn_after_commit(&mut self, task_id: &str, mut cleanup: AfterCommit) {
        // 自动哈希、插件与改名紧接着就会访问成品，不能等后台清理才放开。
        cleanup.release_outputs();
        self.after_commits.retain(|_, done| !done.is_cancelled());
        let done = CancellationToken::new();
        self.after_commits.insert(task_id.to_owned(), done.clone());
        tokio::spawn(async move {
            // 清理 panic 也要放行等待者。
            let _done = done.drop_guard();
            cleanup.run().await;
        });
    }

    /// Publish the final paused frame after the matching downloader generation
    /// has stopped and persisted its flushed byte count.
    ///
    /// Reports whether the task completed despite the pause, and whether a resume
    /// request arrived during cancellation and may now safely start a new
    /// generation.
    ///
    /// `finished`：worker 交回的是成品，且完成态已写进库。
    pub(super) async fn finish_pending_pause(
        &mut self,
        task_id: &str,
        pending: &StoppingRun,
        finished: bool,
    ) -> PauseSettled {
        let task = match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) => task,
            Ok(None) => return PauseSettled::default(),
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load task after pause flush",
                    &error,
                );
                if !finished && !pending.resume_requested {
                    if !self.uncommitted.contains_key(task_id) {
                        self.defer_commit(task_id, pending.generation, WorkerOutcome::Cancelled, 0);
                    }
                    if let Some(late) = self.uncommitted.get_mut(task_id) {
                        late.notify = pending.notify;
                        late.unannounced = true;
                    }
                }
                return PauseSettled {
                    completed: finished,
                    resume: pending.resume_requested && !finished,
                };
            }
        };
        if task.status == 2 {
            if self
                .progress_tx
                .bound(FrameSource::RunEnd(pending.generation))
                .send(ProgressUpdate {
                    task_id: task_id.to_string(),
                    downloaded_bytes: task.downloaded_bytes,
                    total_bytes: task.total_bytes,
                    status: 2,
                    error_message: String::new(),
                    file_name: task.file_name.clone(),
                    segment_details: None,
                    ..Default::default()
                })
                .await
                .is_err()
            {
                // 接收方随 actor/预览生命周期退出，不再需要此一次性通知。
                tracing::debug!("download-manager notification receiver closed");
            }
            self.send_segments_from_db(task_id, task.total_bytes).await;
            if pending.notify {
                let event =
                    self.webhook_event_from_task(crate::model::WebhookEventKind::TaskPaused, &task);
                self.emit_task_event(event);
            }
        }

        // 已定稿的录制保持完成，其余情形恢复请求都在 writer 退出后执行。
        PauseSettled {
            completed: task.status == 3,
            resume: pending.resume_requested && matches!(task.status, 0..=2 | 4 | 5),
        }
    }

    /// 重复种子占位任务不算失败：删除占位行（不进自动重试 / 插件 onError / task.failed
    /// webhook），发 DuplicateTorrentDetected 事件由宿主提示用户并指向已有任务。
    #[cfg(feature = "bt")]
    async fn remove_duplicate_task(&mut self, task_id: &str, owner_id: String) {
        let existing_name = match self.db.load_task_by_id(&owner_id).await {
            Ok(Some(t)) => t.file_name,
            _ => String::new(),
        };
        log_info!(
            "[manager] duplicate torrent: removing placeholder task {} (existing task {})",
            task_id,
            owner_id
        );
        match self.db.delete_duplicate_torrent_task(task_id).await {
            Ok(sources) => {
                self.forget_deleted(task_id).await;
                self.broadcast_deleted_rss_sources(sources).await;
            }
            Err(error) => {
                crate::logger::report_error("BT", "delete duplicate placeholder", &error);
                // 留下标记，启动清理据此补删。
                let marker = format!("{}{owner_id}", bt_downloader::DUPLICATE_TORRENT_MSG_PREFIX);
                if let Err(error) = self.db.update_task_status(task_id, 4, &marker).await {
                    crate::logger::report_error("BT", "mark duplicate placeholder", &error);
                }
            }
        }
        self.sink.emit(EngineEvent::DuplicateTorrentDetected {
            task_id: task_id.to_string(),
            existing_task_id: owner_id,
            existing_name,
        });
        self.send_tasks_snapshot().await;
        self.broadcast_queue_positions();
        self.sync_queue_occupancy();
        self.maybe_wal_checkpoint().await;
        self.maybe_release_bt_session().await;
    }

    /// 终态已落库：排程自动重试，发出完成 / 失败通知。读不出任务行时退避后重来，`attempt` 为
    /// 已经失败的次数，`resume_requested` 随登记留给重来的那次。返回是否已收尾。
    async fn after_terminal(
        &mut self,
        task_id: &str,
        generation: u64,
        attempt: u32,
        resume_requested: Option<bool>,
    ) -> bool {
        let task = match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) => task,
            Ok(None) => return true,
            Err(error) => {
                crate::logger::report_error("download-manager", "load finished task", &error);
                if attempt < MAX_COMMIT_RETRIES {
                    let outcome = WorkerOutcome::Committed(None);
                    self.defer_commit(task_id, generation, outcome, attempt);
                    if let Some(pending) = self.uncommitted.get_mut(task_id) {
                        pending.recorded = true;
                        pending.resume_requested = resume_requested;
                    }
                }
                return false;
            }
        };
        #[cfg(feature = "plugins")]
        let mut task = task;
        #[cfg(feature = "plugins")]
        self.pending_failure_diagnostics.remove(task_id);
        // 本轮是否已排程恢复——决定 `task.failed` 是否应立即发出。
        let retry_pending =
            self.schedule_route_failover(&task).await || self.schedule_auto_retry(&task);
        // 跳过采纳的已有文件不是本任务产物：不打来源标记、不触发插件 onDone
        // （webhook task.completed 照常）。
        let adopted = task.status == 3 && self.has_unowned_existing_path(task_id).await;
        let source_mark = if task.status == 3 {
            self.finish_success(&task, adopted)
        } else {
            None
        };
        let terminal_failure = task.status == 4 && task.error_message != CANCELLED_ERROR_MESSAGE;
        #[cfg(feature = "plugins")]
        let terminal_failure = self
            .notify_plugins(&mut task, generation, adopted, retry_pending)
            .await
            && terminal_failure;
        if terminal_failure && !retry_pending {
            let retries = self.retry.count(task_id);
            log_terminal_task_failure(&task, generation, retries);
        }

        #[cfg(all(feature = "bt", feature = "plugins"))]
        if task.status == 3
            && is_bt_url(&task.url)
            && !adopted
            && let Err(error) = self.schedule_bt_archive(&task).await
        {
            crate::logger::report_warning("BT", "schedule content archive", error.as_ref());
        }

        #[cfg(all(feature = "bt", feature = "plugins"))]
        let archive_pending = self.bt_archive_results.lock().await.contains_key(task_id);
        #[cfg(not(all(feature = "bt", feature = "plugins")))]
        let archive_pending = false;
        if task.status == 3
            && task.file_hash.is_empty()
            && !archive_pending
            && let Some(algorithm) = self.hash_after_download
        {
            self.spawn_auto_file_hash(task_id, algorithm, source_mark)
                .await;
        }

        if task.status == 3
            && !adopted
            && let Some(source) = &self.peer_source
        {
            let path = std::path::Path::new(&task.save_dir).join(&task.file_name);
            source.finished(task_id, &path);
        }

        // Webhook 语义生命周期事件——与插件通知平面同点位。`task.failed`
        // 只在自动重试**彻底放弃**后发出（重试期间保持静默），否则一次
        // 网络抖动会给用户连发四条失败通知。
        let webhook_kind = if task.status == 3 {
            Some(crate::model::WebhookEventKind::TaskCompleted)
        } else if task.status == 4 && !retry_pending {
            Some(crate::model::WebhookEventKind::TaskFailed)
        } else {
            None
        };
        if let Some(kind) = webhook_kind {
            let event = self.webhook_event_from_task(kind, &task);
            // Publish the authoritative terminal row before its notice, in
            // the same manager turn. Unlike progress, TaskChanged cannot
            // be coalesced past the notice or a later attempt.
            self.sink.emit(EngineEvent::TaskChanged(Box::new(task)));
            self.emit_task_event(event);
        }
        true
    }

    /// Auto 代理：传输失败归因到具体路径，并尝试一次备用链路。返回是否已排程。
    async fn schedule_route_failover(&mut self, task: &TaskInfo) -> bool {
        let task_id = task.task_id.as_str();
        let manual_resume = task.record_flv || requires_manual_resume(&task.error_message);
        if task.status == 4
                && !manual_resume
                && task.request_method.is_empty()
                && self.proxy_config.mode == ProxyMode::Auto
                && task.proxy_url.is_empty()
                // 站点规则与协议固定出口不参与 Auto 换路：否则会把其失败归因到 Auto，
                // 并排程不适用的备用路径。出口标签记录实际下载协议的决定（含插件解析、
                // 独立音轨）；源链接上的覆盖也保守地阻止换路，旧库空标签且无覆盖仍可换路。
                && !crate::route::is_rule_label(&task.auto_route)
                && !crate::protocol_proxy::is_fixed_route(&task.auto_route)
                && self
                    .protocol_proxies
                    .raw(DownloadProtocol::for_source(&task.url, false, task.hls_hint))
                    .is_empty()
                && !is_bt_url(&task.url)
                && !is_ed2k_url(&task.url)
                && let Some(host) = crate::conn_policy::extract_host(&task.url)
        {
            let transport_failed = crate::auto_proxy::is_route_transport_error(&task.error_message);
            let network_reachable = crate::route_health::network_reachable();
            // 失败归因到具体路径（整机断网与路径无关，不记）：该路径近期
            // 不再被选作起飞路径，也不再作为备用链路目标。旧库裸 `proxy:*`
            // 标签无法确定是哪条代理，沿用作废两条代理先验的旧语义。
            if transport_failed && network_reachable {
                match crate::auto_proxy::route_of_label(&task.auto_route) {
                    Some(route) => {
                        log_info!(
                            "[manager] auto-proxy: task {} host {} 路径 {:?} 传输失败，记入路径失败权重",
                            task_id,
                            host,
                            route
                        );
                        crate::route_health::record_path_failure(&host, route, &self.db);
                    }
                    None if task.auto_route.starts_with("proxy") => {
                        crate::route_health::clear_proxy_prior(&host, &self.db);
                    }
                    None => {}
                }
            }

            // 备用链路顺序：先验更快的代理优先；近期走不通的路径（含探测
            // 竞速里刚失败的）不再作为目标。
            self.proxy_config.warm_system_proxy("").await;
            let mut candidates = crate::auto_proxy::resolve_candidates(&self.proxy_config);
            candidates.retain(|c| {
                !crate::route_health::path_blocked(&host, crate::route::RoutePath::Proxy(c.source))
            });
            candidates.sort_by(|a, b| {
                let bps = |c: &crate::auto_proxy::ProxyCandidate| {
                    crate::route_health::path_prior(&host, crate::route::RoutePath::Proxy(c.source))
                        .map_or(0.0, |p| p.bps)
                };
                bps(b).total_cmp(&bps(a))
            });
            if crate::route_health::no_switch_active(&host) {
                candidates.clear();
            }
            let candidate_sources: Vec<_> = candidates
                .iter()
                .map(|candidate| candidate.source)
                .collect();
            let direct_usable = network_reachable
                && !crate::route_health::path_blocked(&host, crate::route::RoutePath::Direct);
            let attempts = self.retry.attempted_mut(task_id);
            let target = auto_failover_target(
                &task.auto_route,
                &task.error_message,
                &candidate_sources,
                direct_usable,
                attempts,
            );

            if let Some(target) = target {
                let label = match target {
                    AutoFailoverTarget::Proxy(crate::route::CandidateSource::ManualFields) => {
                        "手动代理"
                    }
                    AutoFailoverTarget::Proxy(crate::route::CandidateSource::System) => "系统代理",
                    AutoFailoverTarget::Direct => "直连",
                };
                tracing::debug!(
                    task_id,
                    host,
                    route = label,
                    "transport failed; retrying on alternate route"
                );
                self.retry.set_failover(task_id, target);
                let queue_id = task.queue_id.clone();
                self.retry_schedule(task_id, queue_id, std::time::Duration::ZERO);
                return true;
            }
        }

        false
    }

    /// 瞬时网络错误的延迟重试，返回是否已排程。上限由 `max_auto_retries` 决定：
    ///   -1   = 无限重试（按 `auto_retry_delay_secs` 递增，封顶 MAX_AUTO_RETRY_DELAY_SECS）
    ///    0   = 关闭自动重试，任务直接保持 error 状态
    ///  1..n = 最多重试 n 次
    fn schedule_auto_retry(&mut self, task: &TaskInfo) -> bool {
        let task_id = task.task_id.as_str();
        // 通用自动重试只在备用链路没有接管本轮时参与。备用链路始终有
        // 一次机会，即使用户把 max_auto_retries 设为 0 或配额已耗尽。
        if task.status != 4
            || task.record_flv
            || !task.request_method.is_empty()
            || !is_retriable_error(&task.error_message)
        {
            return false;
        }
        let Some(attempt) = self.retry.consume(task_id) else {
            return false;
        };
        let delay = self.retry.delay(attempt);
        tracing::debug!(
            task_id,
            attempt,
            delay_secs = delay.as_secs(),
            "task retry scheduled"
        );
        self.retry_schedule(task_id, task.queue_id.clone(), delay);
        true
    }

    /// 成功完成：清掉本轮的重试状态，并在后台为产物打来源标记。
    fn finish_success(&mut self, task: &TaskInfo, adopted: bool) -> Option<JoinHandle<()>> {
        let task_id = task.task_id.as_str();
        // Completed transactions must not retain request bodies that may carry credentials.
        self.replayable_requests.remove(task_id);
        self.hls_sessions.remove(task_id);
        self.retry.forget(task_id);
        self.report_retry_pending();
        // 来源标记：插件 onDone 可能移动/改写文件，须在通知前打上。后台执行，
        // 不阻塞 actor；BT 多文件产物是目录，由模块递归展开。
        // 开启「使用服务器文件时间」时标记不得刷掉服务器时间（Windows NTFS
        // 写 ADS 会改主文件修改时间）；BT / eD2k 没有服务器时间，不付回写成本。
        if !adopted && let Some(target) = task_target_path(&task.save_dir, &task.file_name) {
            let host_url = if task.origin_url.is_empty() {
                task.url.clone()
            } else {
                task.origin_url.clone()
            };
            let keep_mtime =
                self.use_server_time && !is_bt_url(&task.url) && !is_ed2k_url(&task.url);
            return crate::mark_of_the_web::spawn_mark_downloaded(
                target,
                host_url,
                task.referrer.clone(),
                keep_mtime,
            );
        }
        None
    }

    /// 通知平面：onDone / onError（fire-and-forget）。onError 内脚本可经
    /// flux.task.requestRetry 命令式重试（受 max_auto_retries 约束）。
    /// 返回是否应立即记录最终失败；交给插件诊断延后记录时为 `false`。
    #[cfg(feature = "plugins")]
    async fn notify_plugins(
        &mut self,
        task: &mut TaskInfo,
        generation: u64,
        adopted: bool,
        retry_pending: bool,
    ) -> bool {
        let task_id = task.task_id.clone();
        let task_id = task_id.as_str();
        let manual_resume = task.record_flv || requires_manual_resume(&task.error_message);
        let mut terminal_failure =
            task.status == 4 && task.error_message != CANCELLED_ERROR_MESSAGE;
        if let Some(pm) = &self.plugin_manager {
            if task.status == 3 && !adopted && !task.html_only {
                let file_path = format!("{}/{}", task.save_dir, task.file_name);
                // 轨对任务补充音频 sidecar 信息：mux 成功 → sidecar 已删，
                // muxed=true；mux 失败降级 → sidecar 独立存在，audio_path=Some。
                // 非轨对任务两者取默认（None/false）。以磁盘实况为准，不依赖
                // dash 下载器回传状态。
                let is_track_pair = matches!(
                    self.db.load_audio_url(task_id).await,
                    Ok(Some(ref a)) if !a.is_empty()
                );
                let (audio_path, muxed) = if is_track_pair {
                    let sidecar = crate::output::build_audio_path(std::path::Path::new(&file_path));
                    if tokio::fs::try_exists(&sidecar).await.unwrap_or(false) {
                        (Some(sidecar.to_string_lossy().into_owned()), false)
                    } else {
                        (None, true)
                    }
                } else {
                    (None, false)
                };
                let (writes, notify) = pm
                    .completion_notification(crate::plugin::PluginEvent::Done {
                        task_id: task_id.to_string(),
                        url: task.url.clone(),
                        file_path,
                        audio_path,
                        muxed,
                    })
                    .await;
                // A transport checksum or staged reuse digest describes
                // the downloaded bytes, not the artifact after onDone.
                if writes && !task.file_hash.is_empty() {
                    match self
                        .db
                        .commit_task_file_hash(
                            task_id,
                            &task.completed_at,
                            (&task.save_dir, &task.file_name),
                            "",
                        )
                        .await
                    {
                        Ok(true) => {
                            task.file_hash.clear();
                            notify();
                        }
                        Ok(false) => {}
                        Err(error) => crate::logger::report_warning(
                            "plugin",
                            "clear file hash before completion hook",
                            &error,
                        ),
                    }
                } else {
                    notify();
                }
            } else if task.status == 4 {
                let mut work = pm
                    .track_failure_notification(crate::plugin::PluginEvent::Error {
                        task_id: task_id.to_string(),
                        url: task.url.clone(),
                        message: task.error_message.clone(),
                    })
                    .await;
                if !manual_resume && !is_bt_url(&task.url) && !is_ed2k_url(&task.url) {
                    let ic = self.task_interceptor(task_id, &task.url, &task.url).await;
                    if crate::intercept::wants(
                        ic.as_ref(),
                        crate::intercept_port::InterceptStage::Failed,
                    ) {
                        let retry_tx = self.plugin_retry_tx.clone();
                        let retry_marks = self.retry.interceptor_marks();
                        let ctx = crate::intercept::ctx::task_ctx_from_row(
                            task,
                            &task.url,
                            crate::url_kind::protocol_kind_for_source(
                                &task.url,
                                false,
                                task.hls_hint,
                            ),
                        );
                        let error_message = task.error_message.clone();
                        let http_status = extract_http_status(&task.error_message);
                        let retry_count = self.retry.count(task_id);
                        let notes = crate::intercept::ActivityNotes::new(
                            self.db.clone(),
                            self.sink.clone(),
                            task_id.to_string(),
                        );
                        let retry_task_id = task_id.to_string();
                        work.push(pm.runtime_handle().spawn(async move {
                            let delay = crate::intercept::drive::run_failed(
                                ic.as_ref(),
                                &notes,
                                &ctx,
                                error_message,
                                http_status,
                                retry_count,
                            )
                            .await;
                            if let Some(delay) = delay {
                                retry_marks
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .insert(retry_task_id.clone());
                                if retry_tx
                                    .send(PluginRetryEvent::Retry {
                                        task_id: retry_task_id.clone(),
                                        delay_ms: delay,
                                    })
                                    .is_err()
                                {
                                    retry_marks
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .remove(&retry_task_id);
                                    tracing::debug!("plugin retry receiver closed");
                                }
                            }
                        }));
                    }
                }
                if terminal_failure && !retry_pending && !work.is_empty() {
                    terminal_failure = false;
                    self.defer_failure_diagnostic(
                        task_id,
                        generation,
                        work,
                        tokio::time::Instant::now() + PLUGIN_FAILURE_DIAGNOSTIC_DELAY,
                    );
                }
            }
        }
        terminal_failure
    }
}
