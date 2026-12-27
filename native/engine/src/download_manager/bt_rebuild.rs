//! BT 会话重建：旧会话的收尾在 actor 之外进行，期间不启动任何 BT 任务。
//!
//! [`DownloadManager::invalidate_bt_session`] 停下旧会话上的任务后立即返回；等 worker 退出与
//! 关停会话由后台作业完成，再经事件循环交回 [`DownloadManager::finish_bt_rebuild`]。

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::run_registry::Stopped;
use super::{DownloadManager, QueuedTask, ReseedStart, is_bt_url, wait_for_download_exit};
use crate::bt_downloader::SharedBtSession;
use crate::bt_seeding::SeedingStopReason;
use crate::events::EngineEvent;
use crate::logger::log_info;
use crate::model::{SEEDING_STATUS_ACTIVE, SEEDING_STATUS_QUEUED, TaskInfo};

/// 等旧 worker 退出与在途 `add_torrent` 结束的共用上限。
const RELEASE_WAIT_BUDGET: Duration = Duration::from_secs(5);
const INFLIGHT_POLL_INTERVAL: Duration = Duration::from_millis(100);

pub(super) const REBUILDING_MESSAGE: &str = "BitTorrent is restarting. Try again in a moment.";

/// 进行中的重建。存在期间会话为空，BT 起跑留在等待队列，做种请求登记到 `seeders`。
#[derive(Default)]
pub(super) struct BtRebuild {
    seeders: Vec<String>,
    skip_check: Vec<String>,
    job: Option<JoinHandle<()>>,
}

/// 任务已完成且仍应做种（做种中或排队）。
pub(super) fn wants_seeding(task: &TaskInfo) -> bool {
    task.status == 3
        && [SEEDING_STATUS_ACTIVE, SEEDING_STATUS_QUEUED].contains(&task.seeding_status)
}

/// 会话正挂着该任务的做种，或正在校验挂载。先读在途挂载、再读做种表：挂载登记做种后才
/// 注销在途。
pub(super) async fn seeder_mounted(bt: &SharedBtSession, task_id: &str) -> bool {
    bt.reseeding_task_ids().iter().any(|id| id == task_id)
        || bt
            .seeding_manager()
            .all_task_ids()
            .await
            .iter()
            .any(|id| id == task_id)
}

/// 旧会话已关停。
pub(crate) struct BtSessionReleased {
    /// 超时仍未退出的 worker，交回运行登记。
    workers: Vec<(String, JoinHandle<()>)>,
    /// 旧会话的监听端口确认释放。
    port_free: bool,
}

impl DownloadManager {
    /// 释放 BT 会话；BT 仍启用时以新配置重建并接回原有任务。
    ///
    /// 对齐 qBittorrent「改设置不打断任务」：在跑的下载由各自的结束回执恢复，做种 / 排队做种 /
    /// 正在校验挂载的任务从磁盘重新挂载。BT 被禁用时下载落回暂停（status 2），做种落「会话释放」
    /// 停止态。只有会话级设置（端口 / DHT / UPnP / uTP / MSE / 上传槽数）与启用开关走这里；
    /// tracker 列表经 [`Self::set_bt_config`] 热生效，不重建。
    pub async fn invalidate_bt_session(&mut self) {
        // BT 刚被禁用时，排队中的 BT 项立即落回暂停（不必等下一次 drain）。
        self.park_pending_bt_tasks().await;
        if self.bt_session.is_none() {
            self.retry_pending_seeders().await;
            return;
        }
        let carry_over = self.bt_config.enabled;
        // 已采样未落库的上传与做种时长先落库，随后的注销不丢数据。
        self.flush_seed_times().await;
        let Some(bt) = self.bt_session.take() else {
            return;
        };
        self.bt_rebuild = Some(BtRebuild::default());

        // 宣布关停：在途的重新挂载不再向旧会话登记。先读在途挂载、再取消、最后读做种表：
        // 取消会让挂载任务立刻退出并注销在途登记，反过来读会漏掉它；正常完成的则先登记做种
        // 才注销。
        let mut seeders = bt.reseeding_task_ids();
        bt.closing_token().cancel();
        for id in bt.seeding_manager().all_task_ids().await {
            if !seeders.contains(&id) {
                seeders.push(id);
            }
        }
        for tid in &seeders {
            if let Some(seed) = bt.unregister_seeder(tid).await
                && let Err(error) = self
                    .db
                    .settle_seeding(tid, seed.seed_time_secs, seed.unpersisted_upload)
                    .await
            {
                crate::logger::report_error("download-manager", "persist task state", &error);
            }
        }
        if carry_over {
            // 排队态让过期清理跳过它们，期间退出或崩溃也由下次启动续上。
            // 校验期间被用户停止做种的仍在在途名单里，不能改回排队。
            let wanted: Vec<String> = self
                .live_seeders(&seeders)
                .await
                .into_iter()
                .map(|task| task.task_id)
                .collect();
            self.mark_pending_reseed(&wanted).await;
        } else {
            self.release_seeders(&seeders).await;
        }

        let workers = self.stop_bt_downloads(&bt, carry_over).await;
        log_info!(
            "[manager] {} BT session for config change ({} seeder(s), {} download(s))",
            if carry_over {
                "rebuilding"
            } else {
                "releasing"
            },
            seeders.len(),
            workers.len()
        );
        let job = self.spawn_session_release(bt, workers);
        if let Some(rebuild) = &mut self.bt_rebuild {
            rebuild.job = Some(job);
            if carry_over {
                rebuild.seeders.append(&mut seeders);
            }
        }
        if !carry_over {
            self.purge_after_seeding_stopped().await;
        }
    }

    /// 没有任务再需要会话：关停它。旧会话要过几秒才放开监听端口，而端口范围默认只有一个，
    /// 所以期间新来的 BT 任务同样留在队列里，由 [`Self::finish_bt_rebuild`] 启动。
    pub(super) fn release_idle_bt_session(&mut self) {
        let Some(bt) = self.bt_session.take() else {
            return;
        };
        self.bt_rebuild = Some(BtRebuild {
            job: Some(self.spawn_session_release(bt, Vec::new())),
            ..BtRebuild::default()
        });
    }

    fn spawn_session_release(
        &self,
        bt: Arc<SharedBtSession>,
        workers: Vec<(String, JoinHandle<()>)>,
    ) -> JoinHandle<()> {
        let released = self.bt_released_tx.clone();
        tokio::spawn(async move {
            if released.send(release_session(bt, workers).await).is_err() {
                tracing::debug!("engine stopped before the BT session was released");
            }
        })
    }

    /// 会话此前没建起来（如监听端口被占用），做种都停在排队：用新配置再挂载一次；BT 被禁用时
    /// 落成停止。
    async fn retry_pending_seeders(&mut self) {
        let mut seeders: Vec<String> = match self
            .db
            .load_tasks_with_seeding_status(SEEDING_STATUS_QUEUED)
            .await
        {
            Ok(tasks) => tasks
                .into_iter()
                .filter(wants_seeding)
                .map(|task| task.task_id)
                .collect(),
            Err(error) => {
                crate::logger::report_error("download-manager", "load pending seeders", &error);
                return;
            }
        };
        if seeders.is_empty() {
            return;
        }
        // 旧会话还在关停：一并交给收尾，按那时的配置挂载或停止。
        if let Some(rebuild) = &mut self.bt_rebuild {
            seeders.retain(|id| !rebuild.seeders.contains(id));
            rebuild.seeders.append(&mut seeders);
            return;
        }
        if !self.bt_config.enabled {
            self.release_seeders(&seeders).await;
            self.purge_after_seeding_stopped().await;
            return;
        }
        let unmarked = self
            .remount_seeders(BtRebuild {
                seeders,
                ..BtRebuild::default()
            })
            .await;
        tracing::debug!(unmarked = unmarked.len(), "remounted pending seeders");
    }

    /// 旧会话已关停：接回做种，再启动重建期间留在队列里的 BT 任务。
    pub(crate) async fn finish_bt_rebuild(&mut self, released: BtSessionReleased) {
        for (task_id, handle) in released.workers {
            self.runs.restore_worker(&task_id, handle);
        }
        let Some(rebuild) = self.bt_rebuild.take() else {
            return;
        };
        if !self.bt_config.enabled {
            // 重建期间 BT 被禁用。
            self.release_seeders(&rebuild.seeders).await;
            self.park_pending_bt_tasks().await;
            self.reconcile_priority().await;
            self.purge_after_seeding_stopped().await;
            return;
        }
        if !released.port_free {
            log_info!("[manager] rebuild BT session: old session did not confirm its shutdown");
        }
        if !rebuild.seeders.is_empty() {
            let unmarked = self.remount_seeders(rebuild).await;
            self.purge_expired_completed_records_except(
                self.completed_record_retention_days < 0,
                &unmarked,
            )
            .await;
        }
        // BT 不占并发名额，与新建 / 恢复时一样直接启动。
        for queued in self.queue.pending.drain_bt() {
            if self.runs.is_active(&queued.task_id) {
                continue;
            }
            self.start_queued(queued).await;
        }
        self.reconcile_priority().await;
        self.broadcast_queue_positions();
        self.drain_queue().await;
        self.sync_queue_occupancy();
    }

    /// 停机：交出未完成的重建作业。做种已写成排队，下次启动续上。
    pub(super) fn take_bt_rebuild_job(&mut self) -> Option<JoinHandle<()>> {
        self.bt_rebuild.take().and_then(|rebuild| rebuild.job)
    }

    /// 重建期间的做种请求：写成排队，会话就绪后挂载。返回 `false` 表示没有在重建。
    pub(super) async fn defer_seeding_to_rebuild(&mut self, task_id: &str) -> bool {
        let Some(rebuild) = &mut self.bt_rebuild else {
            return false;
        };
        if !rebuild.seeders.iter().any(|id| id == task_id) {
            rebuild.seeders.push(task_id.to_owned());
        }
        self.mark_pending_reseed(&[task_id.to_owned()]).await;
        true
    }

    /// 库里仍在做种、却没有会话挂着它（重建时正被编辑，或重建读完做种表后才完成）：
    /// 交给重建中的会话，已重建完则直接挂上。会话建不起来时保持排队，由下次启动续上。
    pub(super) async fn remount_orphan_seeder(&mut self, task_id: &str) {
        let ids = [task_id.to_owned()];
        if self.runs.is_closed() || self.live_seeders(&ids).await.is_empty() {
            return;
        }
        if !self.bt_config.enabled {
            // 禁用 BT 时它不在会话里，没有随会话一起停下。
            self.release_seeders(&ids).await;
            self.purge_after_seeding_stopped().await;
            return;
        }
        if self.defer_seeding_to_rebuild(task_id).await {
            return;
        }
        // 它是唯一的做种时，重建没有别的可挂，不会建新会话。
        if let Err(error) = self.ensure_bt_session().await {
            log_info!("[manager] remount seeder {task_id}: BT session init failed: {error:#}");
            return;
        }
        let Some(bt) = self.bt_session.clone() else {
            return;
        };
        if !seeder_mounted(&bt, task_id).await {
            self.restore_after_move(task_id, true, false).await;
        }
    }

    /// 本地做种「跳过校验」：重建期间先记下，挂载前交给新会话。
    pub(super) fn defer_skip_check(&mut self, task_id: &str) -> bool {
        let Some(rebuild) = &mut self.bt_rebuild else {
            return false;
        };
        rebuild.skip_check.push(task_id.to_owned());
        true
    }

    /// 停下旧会话上的下载并交出 worker。`resume` 时恢复请求挂在运行登记上，由结束回执接回；
    /// 用户在此期间暂停会撤销它。
    async fn stop_bt_downloads(
        &mut self,
        bt: &SharedBtSession,
        resume: bool,
    ) -> Vec<(String, JoinHandle<()>)> {
        let ids: Vec<String> = self
            .runs
            .iter_active()
            .filter(|(_, run)| run.is_bt)
            .map(|(id, _)| id.clone())
            .collect();
        let mut workers = Vec::with_capacity(ids.len());
        for tid in ids {
            // 已持久化完成或规则拒绝、回执还在排队：由回执收尾，不能改写成暂停。
            if matches!(self.db.load_task_by_id(&tid).await, Ok(Some(task)) if matches!(task.status, 3 | 4))
            {
                continue;
            }
            let Some(stopped) = self.runs.stop(&tid, false, resume) else {
                continue;
            };
            if stopped == Stopped::Idle {
                // 还在等插件解析，没有 worker 会交回回执来恢复它：直接排队，会话就绪后重新解析。
                self.clear_pending_resolve(&tid);
                if resume && let Ok(Some(task)) = self.db.load_task_by_id(&tid).await {
                    self.queue_resume(task).await;
                    continue;
                }
            }
            if resume {
                self.list_startup_resume(&tid).await;
            }
            if let Some(handle) = self.runs.hand_off(&tid) {
                workers.push((tid.clone(), handle));
            }
            // Pause the torrent handle in the session so librqbit
            // flushes its piece-level state to disk.
            if let Err(error) = bt.pause_task(&tid).await {
                crate::logger::report_error("download-manager", "pause BT task", &error);
            }
            if let Err(error) = self.db.update_task_status(&tid, 2, "").await {
                crate::logger::report_error("download-manager", "persist task state", &error);
                continue;
            }
            if let Ok(Some(t)) = self.db.load_task_by_id(&tid).await {
                let total_bytes = t.total_bytes;
                self.sink.emit(EngineEvent::TaskProgress {
                    task_id: tid.clone(),
                    status: 2,
                    downloaded_bytes: t.downloaded_bytes,
                    total_bytes,
                    speed: 0,
                    file_name: t.file_name,
                    save_dir: t.save_dir,
                    url: t.url,
                    error_message: String::new(),
                    upload_speed_bps: 0,
                    uploaded_bytes: t.uploaded_bytes,
                    seeding_status: t.seeding_status,
                    seeding_message: t.seeding_message,
                    seeding_time_secs: t.seeding_time_secs,
                });
                self.send_segments_from_db(&tid, total_bytes).await;
            }
            // 会话就绪后会接着下载的仍算在途，让位任务继续让位。
            if !resume && self.priority_task_id.as_deref() == Some(tid.as_str()) {
                self.clear_priority().await;
            }
        }
        workers
    }

    /// 做种随会话一起停止：落「会话释放」并进保留期宽限。用户已停止的保持原因不变。
    async fn release_seeders(&mut self, ids: &[String]) {
        for task in self.live_seeders(ids).await {
            self.mark_session_released(&task.task_id).await;
        }
    }

    /// 把已完成任务的做种状态落成「会话释放」。
    pub(super) async fn mark_session_released(&mut self, task_id: &str) {
        let reason = SeedingStopReason::SessionReleased;
        if let Err(error) = self
            .db
            .update_task_seeding_status(task_id, reason.as_i32(), reason.message())
            .await
        {
            crate::logger::report_error("download-manager", "persist task state", &error);
            return;
        }
        self.emit_progress_from_db(task_id, 3, reason.as_i32(), reason.message(), 0)
            .await;
        self.hold_retention_grace([task_id]);
    }

    /// 仍应做种的任务；重建期间被删除、停止做种或重新下载的不在其中。
    pub(super) async fn live_seeders(&self, ids: &[String]) -> Vec<TaskInfo> {
        match self.db.load_tasks_by_ids(ids).await {
            Ok(mut tasks) => {
                tasks.retain(wants_seeding);
                tasks
            }
            Err(error) => {
                crate::logger::report_error("download-manager", "load released seeders", &error);
                Vec::new()
            }
        }
    }

    /// 在新会话上重新挂载做种。返回没能写成排队的 id，清理这一轮跳过它们。
    async fn remount_seeders(&mut self, rebuild: BtRebuild) -> Vec<String> {
        let mut seeders = self.live_seeders(&rebuild.seeders).await;
        // 正在搬移或编辑的由各自的收尾挂载。
        seeders.retain(|task| !self.bt_move_running(&task.task_id));
        if seeders.is_empty() {
            return Vec::new();
        }
        if let Err(error) = self.ensure_bt_session().await {
            log_info!("[manager] rebuild BT session: init failed, seeders stay pending: {error:#}");
            return Vec::new();
        }
        let Some(bt) = self.bt_session.clone() else {
            return Vec::new();
        };
        for id in &rebuild.skip_check {
            bt.skip_next_check(id).await;
        }
        let reason = SeedingStopReason::SessionReleased;
        let mut unmarked = Vec::new();
        for mut task in seeders {
            // 挂载失败时回退到的停止原因。
            task.seeding_status = reason.as_i32();
            task.seeding_message = reason.message().to_owned();
            if matches!(
                self.spawn_reseed_from_disk(bt.clone(), &task).await,
                ReseedStart::Unmarked
            ) {
                unmarked.push(task.task_id);
            }
        }
        unmarked
    }
}

impl QueuedTask {
    pub(super) fn is_bt(&self) -> bool {
        is_bt_url(&self.url) || !self.torrent_file_bytes.is_empty()
    }
}

/// 等 worker 落盘退出、在途 `add_torrent`（如磁力链接的元数据解析）结束，再关停会话。
/// 超时则强制关停：关停会取消会话并释放端口。
async fn release_session(
    bt: Arc<SharedBtSession>,
    workers: Vec<(String, JoinHandle<()>)>,
) -> BtSessionReleased {
    let deadline = Instant::now() + RELEASE_WAIT_BUDGET;
    let mut unfinished = Vec::new();
    for (task_id, mut handle) in workers {
        if wait_for_download_exit(&mut handle, deadline, "wait for BT download").await {
            unfinished.push((task_id, handle));
        }
    }
    while bt.has_inflight_adds() && Instant::now() < deadline {
        tokio::time::sleep(INFLIGHT_POLL_INTERVAL).await;
    }
    if bt.has_inflight_adds() {
        log_info!(
            "[manager] invalidate: inflight add_torrent still pending after timeout, forcing shutdown"
        );
    }
    // 旧会话的引用在纯同步线程释放并等它结束：它是最后一个引用时，旧 runtime
    // 限时收尾后 librqbit 会话连同 uTP 套接字一起释放，新会话能绑回同一端口。
    let port_free = tokio::task::spawn_blocking(move || {
        bt.shutdown();
        std::thread::spawn(move || drop(bt)).join().is_ok()
    })
    .await
    .unwrap_or_else(|error| {
        crate::logger::report_error("download-manager", "shut down BT session", &error);
        false
    });
    BtSessionReleased {
        workers: unfinished,
        port_free,
    }
}
