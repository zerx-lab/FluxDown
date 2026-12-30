//! 做种：限额评估、槽位、上传量采样与重启补种。

use super::DownloadManager;
#[cfg(feature = "bt")]
use super::bt_session::BT_DISABLED_MESSAGE;
use super::is_bt_url;
#[cfg(feature = "bt")]
use super::is_magnet;
#[cfg(feature = "bt")]
use super::retention::request_retention_purge;
#[cfg(feature = "bt")]
use crate::bt_downloader;
#[cfg(feature = "bt")]
use crate::bt_downloader::SharedBtSession;
#[cfg(feature = "bt")]
use crate::bt_downloader::TorrentSource;
#[cfg(feature = "bt")]
use crate::bt_seeding::SEED_TIME_FALLBACK_PERSIST_INTERVAL;
#[cfg(feature = "bt")]
use crate::bt_seeding::SeedLimitOverrides;
#[cfg(feature = "bt")]
use crate::bt_seeding::SeedingLimitConfig;
#[cfg(feature = "bt")]
use crate::bt_seeding::SeedingRegistration;
#[cfg(feature = "bt")]
use crate::bt_seeding::SeedingStopReason;
#[cfg(feature = "bt")]
use crate::bt_seeding::SeedingUploadSnapshot;
#[cfg(feature = "bt")]
use crate::bt_seeding::seed_times_persist_due;
#[cfg(feature = "bt")]
use crate::db::Db;
use crate::error::DbError;
use crate::events::EngineEvent;
#[cfg(feature = "bt")]
use crate::events::EventSink;
use crate::logger::log_info;
#[cfg(feature = "bt")]
use crate::model::SEEDING_QUEUED_MESSAGE;
use crate::model::SEEDING_STATUS_ACTIVE;
use crate::model::SEEDING_STATUS_QUEUED;
use crate::model::TaskInfo;
#[cfg(feature = "bt")]
use std::collections::HashMap;
#[cfg(feature = "bt")]
use std::collections::HashSet;
#[cfg(feature = "bt")]
use std::sync::Arc;
#[cfg(feature = "bt")]
use uuid::Uuid;

#[cfg(feature = "bt")]
pub(super) async fn rollback_seeding_registration(
    bt: &SharedBtSession,
    db: &Db,
    task_id: &str,
) -> Result<(), crate::error::DownloadError> {
    bt.pause_task(task_id).await?;
    if let Some(seed) = bt.unregister_seeder(task_id).await {
        db.settle_seeding(task_id, seed.seed_time_secs, seed.unpersisted_upload)
            .await?;
    }
    Ok(())
}

/// 重新挂载的做种状态没写成（出错，或用户已停止做种）时撤下登记。返回是否继续做种。
#[cfg(feature = "bt")]
async fn settle_reseed(
    bt: &SharedBtSession,
    db: &Db,
    task_id: &str,
    confirmed: Result<bool, DbError>,
) -> bool {
    match confirmed {
        Ok(true) => return true,
        Ok(false) => {}
        Err(error) => {
            crate::logger::report_error("download-manager", "persist seeding state", &error);
        }
    }
    if let Err(error) = rollback_seeding_registration(bt, db, task_id).await {
        crate::logger::report_error("download-manager", "roll back seeding activation", &error);
    }
    false
}

/// 做种上传采样发进度帧所需的任务行事实（已落库的累计值）。求值 tick 写库后
/// 刷新；采样帧的累计上传 = `uploaded_bytes` + 做种者未落库的增量。
#[cfg(feature = "bt")]
#[derive(Debug, Clone, Copy)]
pub(super) struct SeedRowTotals {
    downloaded_bytes: i64,
    total_bytes: i64,
    pub(super) uploaded_bytes: i64,
    /// 读库时刻。停止做种会把未落库的上传结算进库，之后重新登记的做种者须重读。
    loaded_at: std::time::Instant,
}

/// 从磁盘重新挂载做种的起步结果。
#[cfg(feature = "bt")]
pub(super) enum ReseedStart {
    /// 已写成排队做种，校验在 BT runtime 上继续。
    Started,
    /// 无法挂载（没有种子字节）。停止原因保持调用方写入的回退态。
    DecidedStop,
    /// 排队态没写上，状态没变。
    Unmarked,
}

/// 供 BT runtime 上的做种恢复任务发进度事件（读最新行，status 恒 3）。
#[cfg(feature = "bt")]
pub(super) async fn emit_seeding_progress(
    db: &Db,
    sink: &Arc<dyn EventSink>,
    task_id: &str,
    seeding_status: i32,
    seeding_message: &str,
) {
    // 读库 + 发出同样要与在途整表快照互斥，见 `Db::lock_event_order`。
    let _order = db.lock_event_order().await;
    match db.load_task_by_id(task_id).await {
        Ok(Some(t)) => {
            sink.emit(EngineEvent::TaskProgress {
                task_id: task_id.to_string(),
                status: 3,
                downloaded_bytes: t.downloaded_bytes,
                total_bytes: t.total_bytes,
                speed: 0,
                file_name: t.file_name.clone(),
                save_dir: t.save_dir.clone(),
                url: t.url.clone(),
                error_message: String::new(),
                upload_speed_bps: 0,
                uploaded_bytes: t.uploaded_bytes,
                seeding_status,
                seeding_message: seeding_message.to_string(),
                seeding_time_secs: t.seeding_time_secs,
            });
        }
        Ok(None) => {}
        Err(error) => {
            let span = tracing::error_span!("seeding_progress", task_id);
            let _guard = span.enter();
            crate::logger::report_error("download-manager", "load seeding progress", &error);
        }
    }
}

#[cfg(feature = "bt")]
impl SeedRowTotals {
    fn of(task: &TaskInfo) -> Self {
        Self {
            downloaded_bytes: task.downloaded_bytes,
            total_bytes: task.total_bytes,
            uploaded_bytes: task.uploaded_bytes,
            loaded_at: std::time::Instant::now(),
        }
    }
}

impl DownloadManager {
    /// Periodically drive the seeding lifecycle:
    /// 1. sample live uploads and persist every seeder's unpersisted upload,
    /// 2. rebalance active seeders against `seed_max_active`（promote/demote）——
    ///    放在落库之后，降级者已采样的上传不会随条目离开活动表而丢失，
    /// 3. accumulate seeding time in memory — it reaches the DB only alongside
    ///    upload deltas, on seeding state transitions / shutdown, or via the
    ///    30-minute fallback (see [`seed_times_persist_due`]),
    /// 4. stop seeders that reached the configured limits,
    /// 5. release the BT session once only paused incomplete tasks have held
    ///    it for [`BT_SESSION_PAUSED_IDLE_GRACE`].
    ///
    /// 实时上传进度帧由 [`Self::tick_seeding_upload`] 按更快的节奏发出。
    /// This is a cheap no-op (zero I/O) when no BT session exists or nothing seeds.
    #[cfg(feature = "bt")]
    pub async fn tick_seeding_evaluation(&mut self) {
        let rows = self.account_seeding_tick().await;
        self.reconcile_seeding_slots().await;
        let to_stop = self.evaluate_seeding_limits(&rows).await;
        let had_stops = !to_stop.is_empty();
        let then_action =
            crate::bt_seeding::SeedingThenAction::parse(&self.bt_config.seed_then_action);
        for (task_id, reason) in to_stop {
            let short = bt_downloader::short_id(&task_id);
            log_info!("[manager] stopping seeder {}: {}", short, reason.message());

            let bt = self.bt_session.clone();
            if let Some(bt) = bt {
                if let Err(error) = bt.pause_task(&task_id).await {
                    crate::logger::report_error("download-manager", "stop seeding task", &error);
                    continue;
                }
                if let Some(seed) = bt.unregister_seeder(&task_id).await {
                    // 停止即结算：把本 stint 的做种时长折进累计值。
                    if let Err(error) = self
                        .db
                        .settle_seeding(&task_id, seed.seed_time_secs, seed.unpersisted_upload)
                        .await
                    {
                        crate::logger::report_error(
                            "download-manager",
                            "persist task state",
                            &error,
                        );
                    }
                }
            }

            if let Ok(Some(t)) = self.db.load_task_by_id(&task_id).await {
                let deleted = match then_action {
                    crate::bt_seeding::SeedingThenAction::DeleteTask => {
                        Some(self.delete_task(&task_id, false).await)
                    }
                    crate::bt_seeding::SeedingThenAction::DeleteTaskAndFiles => {
                        Some(self.delete_task(&task_id, true).await)
                    }
                    crate::bt_seeding::SeedingThenAction::Stop => None,
                };
                match deleted {
                    // 行已删除，不写只会随行消失的停止原因。
                    Some(Ok(())) => continue,
                    // delete_task 已上报原因并保留任务：做种已停，照常写下停止原因。
                    Some(Err(error)) => {
                        tracing::debug!(%error, "seeding limit deletion kept the task");
                    }
                    None => {}
                }
                if let Err(error) = self
                    .db
                    .update_task_seeding_status(&task_id, reason.as_i32(), reason.message())
                    .await
                {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                    continue;
                }
                self.sink.emit(EngineEvent::TaskProgress {
                    task_id: task_id.clone(),
                    status: 3,
                    downloaded_bytes: t.downloaded_bytes,
                    total_bytes: t.total_bytes,
                    speed: 0,
                    file_name: t.file_name.clone(),
                    save_dir: t.save_dir.clone(),
                    url: t.url.clone(),
                    error_message: String::new(),
                    upload_speed_bps: 0,
                    uploaded_bytes: t.uploaded_bytes,
                    seeding_status: reason.as_i32(),
                    seeding_message: reason.message().to_string(),
                    seeding_time_secs: t.seeding_time_secs,
                });
                self.hold_retention_grace([task_id.as_str()]);
            }
        }
        // 停止释放了槽位——立即再平衡，让排队的做种者补位。
        // 达限停止已把 1/8 写成停止原因：再清一次，否则立即模式要等下次完成或重扫。
        // 刚停的这几条在宽限里，到期唤醒后再删。
        if had_stops {
            self.reconcile_seeding_slots().await;
            self.purge_after_seeding_stopped().await;
        }
        // 会话空闲宽限的周期复查点：复用本 tick，不新增宿主的 select 分支。
        self.recheck_bt_session_paused_grace().await;
    }

    /// 无 BT 后端：没有做种者，周期求值为空操作。
    #[cfg(not(feature = "bt"))]
    pub async fn tick_seeding_evaluation(&mut self) {}

    /// Rebalance active seeders against `seed_max_active`: promote queued
    /// seeds while slots are free (unpause + persist + notify) and park
    /// over-cap seeders back into the queue (pause + persist + notify).
    #[cfg(feature = "bt")]
    pub(super) async fn reconcile_seeding_slots(&self) {
        let Some(ref bt) = self.bt_session else {
            return;
        };
        let mgr = bt.seeding_manager();
        mgr.set_cap(self.bt_config.seed_max_active);
        let (activated, demoted) = mgr.reconcile().await;
        for task_id in activated {
            if let Err(e) = bt.resume_task(&task_id).await {
                // unpause 失败不得谎报做种中：回滚注册、结算时长、保持停止
                // 态（用户可再次手动恢复），并把槽位让给下一次 reconcile。
                log_info!(
                    "[manager] seeding promote {}: unpause failed: {}",
                    bt_downloader::short_id(&task_id),
                    e
                );
                if let Some(seed) = mgr.unregister(&task_id).await
                    && let Err(error) = self
                        .db
                        .settle_seeding(&task_id, seed.seed_time_secs, seed.unpersisted_upload)
                        .await
                {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                }
                if let Err(error) = self
                    .db
                    .update_task_seeding_status(
                        &task_id,
                        SeedingStopReason::UserStopped.as_i32(),
                        "seed resume failed",
                    )
                    .await
                {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                    continue;
                }
                self.emit_progress_from_db(
                    &task_id,
                    3,
                    SeedingStopReason::UserStopped.as_i32(),
                    "seed resume failed",
                    0,
                )
                .await;
                self.notify_retention_purge(&task_id);
                continue;
            }
            if let Err(error) = self
                .db
                .set_task_seeding_active(&task_id, chrono::Local::now().timestamp())
                .await
            {
                crate::logger::report_error("download-manager", "persist seeding state", &error);
                if let Err(rollback_error) =
                    rollback_seeding_registration(bt, &self.db, &task_id).await
                {
                    crate::logger::report_error(
                        "download-manager",
                        "roll back seeding activation",
                        &rollback_error,
                    );
                }
                continue;
            }
            self.emit_progress_from_db(&task_id, 3, SEEDING_STATUS_ACTIVE, "", 0)
                .await;
        }
        for (task_id, seed) in demoted {
            // 条目已移入等待队列，不再保存未落库的上传：先结算，暂停失败也不丢。
            if let Err(error) = self
                .db
                .settle_seeding(&task_id, seed.seed_time_secs, seed.unpersisted_upload)
                .await
            {
                crate::logger::report_error("download-manager", "persist task state", &error);
            }
            if let Err(error) = bt.pause_task(&task_id).await {
                crate::logger::report_error("download-manager", "pause seeding task", &error);
                continue;
            }
            if let Err(error) = self.db.set_task_seeding_queued(&task_id).await {
                crate::logger::report_error("download-manager", "persist task state", &error);
                continue;
            }
            self.emit_progress_from_db(
                &task_id,
                3,
                SEEDING_STATUS_QUEUED,
                SEEDING_QUEUED_MESSAGE,
                0,
            )
            .await;
        }
    }

    /// 本 tick 是否该把做种时长快照一并落库：有上传增量（同事务顺带写）或距上次
    /// 落库满 [`SEED_TIME_FALLBACK_PERSIST_INTERVAL`]。纯判定见
    /// [`seed_times_persist_due`]；落库时刻由写库成功后的
    /// [`Self::mark_seed_times_persisted`] 登记，写库失败时下个 tick 会重试。
    #[cfg(feature = "bt")]
    fn seed_times_due(&self, has_upload_delta: bool) -> bool {
        let last = *self
            .last_seed_time_persist
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        seed_times_persist_due(
            has_upload_delta,
            std::time::Instant::now(),
            last,
            SEED_TIME_FALLBACK_PERSIST_INTERVAL,
        )
    }

    /// 登记做种时长刚刚落库（重置兜底计时）。
    #[cfg(feature = "bt")]
    fn mark_seed_times_persisted(&self) {
        *self
            .last_seed_time_persist
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = std::time::Instant::now();
    }

    /// 连同文件删除之前先落库：文件删不掉时任务会保留，而做种者已经注销。
    #[cfg(feature = "bt")]
    pub(super) async fn save_seeding_before_delete(&self, task_ids: &[String]) {
        let Some(bt) = &self.bt_session else {
            return;
        };
        let active = bt.seeding_manager().active_since().await;
        if task_ids.iter().any(|id| active.contains_key(id)) {
            self.flush_seed_times().await;
        }
    }

    /// 正常关机结算：把所有活动做种者已采样未落库的上传与内存累计做种时长落库。
    /// 做种时长平时不按固定周期落库（见 [`SEED_TIME_FALLBACK_PERSIST_INTERVAL`]），
    /// 关机是除状态迁移外最后的落库机会；崩溃/断电最多丢失一个兜底间隔的时长
    /// 与一个 [`crate::bt_seeding::SEEDING_EVAL_INTERVAL`] 的上传。
    #[cfg(feature = "bt")]
    pub(super) async fn flush_seed_times(&self) {
        let Some(bt) = &self.bt_session else {
            return;
        };
        let seeding_mgr = bt.seeding_manager();
        let uploads = seeding_mgr.unpersisted_uploads().await;
        let times = seeding_mgr.seed_time_snapshot().await;
        if uploads.is_empty() && times.is_empty() {
            return;
        }
        match self.db.apply_seeding_tick(&uploads, &times).await {
            Ok(_) => {
                seeding_mgr.mark_uploads_persisted(&uploads).await;
                self.mark_seed_times_persisted();
                self.seed_row_totals
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clear();
            }
            Err(e) => log_info!("[manager] persist seeding state error: {}", e),
        }
    }

    /// 读每个活动做种者的 librqbit 上传计数，把增量计入其未落库累计。
    /// 返回 `(任务 id, 显示上传速率 B/s)`；暂停中（无 live 快照）的做种者跳过。
    #[cfg(feature = "bt")]
    async fn sample_seeder_uploads(
        seeding_mgr: &crate::bt_seeding::SeedingManager,
        task_ids: &[String],
    ) -> Vec<(String, i64)> {
        let mut observed = Vec::with_capacity(task_ids.len());
        let now = std::time::Instant::now();
        for task_id in task_ids {
            let Some(handle) = seeding_mgr.get_handle(task_id).await else {
                continue;
            };
            let stats = handle.stats();
            let Some(live) = stats.live.as_ref() else {
                // 暂停期间没有 live 快照——不能用 0 覆盖。
                continue;
            };
            let snapshot_uploaded = live.snapshot.uploaded_bytes as i64;
            if let Some((_, upload_bps)) = seeding_mgr
                .apply_upload_snapshot(task_id, snapshot_uploaded, now)
                .await
            {
                observed.push((task_id.clone(), upload_bps));
            }
        }
        observed
    }

    /// 做种实时上传帧（每 [`crate::bt_seeding::SEEDING_UPLOAD_SAMPLE_INTERVAL`]）：
    /// 采样各活动做种者的上传，为每个做种者发一条带实时上传速率、累计上传
    /// （已落库 + 未落库）与内存实时做种时长的进度事件。宿主的总上传速率由
    /// 相邻帧的累计增量折算，帧间隔必须与下载进度同为 500ms 级。
    ///
    /// 不写库；任务行事实取自 [`Self::account_seeding_tick`] 刷新的缓存，仅对
    /// 首次出现的做种者批量读一次库。无会话或无做种者时零 I/O。文件名 / 目录 /
    /// 地址留空（各端投影按「空 = 不变」处理）。
    #[cfg(feature = "bt")]
    pub async fn tick_seeding_upload(&self) {
        let Some(ref bt) = self.bt_session else {
            return;
        };
        let seeding_mgr = bt.seeding_manager();
        let active = seeding_mgr.active_since().await;
        let task_ids: Vec<String> = active.keys().cloned().collect();
        let missing: Vec<String> = {
            let mut cache = self
                .seed_row_totals
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cache.retain(|id, row| {
                active
                    .get(id)
                    .is_some_and(|started| *started <= row.loaded_at)
            });
            task_ids
                .iter()
                .filter(|id| !cache.contains_key(*id))
                .cloned()
                .collect()
        };
        if task_ids.is_empty() {
            return;
        }
        if !missing.is_empty() {
            match self.db.load_tasks_by_ids(&missing).await {
                Ok(tasks) => {
                    let mut cache = self
                        .seed_row_totals
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    for task in &tasks {
                        cache.insert(task.task_id.clone(), SeedRowTotals::of(task));
                    }
                }
                Err(e) => log_info!("[manager] seeding upload sample: load rows error: {}", e),
            }
        }

        let observed = Self::sample_seeder_uploads(&seeding_mgr, &task_ids).await;
        let pending: HashMap<String, i64> = seeding_mgr
            .unpersisted_uploads()
            .await
            .into_iter()
            .collect();
        let times: HashMap<String, i64> =
            seeding_mgr.seed_time_snapshot().await.into_iter().collect();
        let cache = self
            .seed_row_totals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (task_id, upload_speed_bps) in observed {
            let Some(row) = cache.get(&task_id) else {
                continue;
            };
            let uploaded_bytes = row
                .uploaded_bytes
                .saturating_add(pending.get(&task_id).copied().unwrap_or(0));
            let seeding_time_secs = times.get(&task_id).copied().unwrap_or(0);
            self.sink.emit(EngineEvent::TaskProgress {
                task_id,
                status: 3,
                downloaded_bytes: row.downloaded_bytes,
                total_bytes: row.total_bytes,
                speed: 0,
                file_name: String::new(),
                save_dir: String::new(),
                url: String::new(),
                error_message: String::new(),
                upload_speed_bps,
                uploaded_bytes,
                seeding_status: 1,
                seeding_message: String::new(),
                seeding_time_secs,
            });
        }
    }

    /// 无 BT 后端：没有做种者，上传采样为空操作。
    #[cfg(not(feature = "bt"))]
    pub async fn tick_seeding_upload(&self) {}

    /// 做种 tick 的统计与落库：先采样一次，再把所有活动做种者未落库的上传合并为
    /// **一个事务**写库，做种时长快照仅在本轮本来就要写库或兜底到点时顺带写入
    /// 同一事务；做种者的任务行用**一次批量读取**取回，并刷新
    /// [`Self::tick_seeding_upload`] 的行缓存。本函数不发进度帧。
    ///
    /// 上传累计用增量法，`tasks.uploaded_bytes` 在 librqbit 计数复位（暂停/恢复或
    /// 会话重建）后仍然正确；写库失败的增量留在内存，下一 tick 重试。
    /// 零上传且未到兜底点时整个 tick 不产生 DB 写（NAS 上休眠的 HDD 不被唤醒）。
    /// 返回的任务行已折入本轮写入的累计上传与内存实时做种时长，供限额求值直接使用。
    #[cfg(feature = "bt")]
    async fn account_seeding_tick(&self) -> HashMap<String, TaskInfo> {
        let Some(ref bt) = self.bt_session else {
            return HashMap::new();
        };
        let seeding_mgr = bt.seeding_manager();
        let task_ids = seeding_mgr.active_task_ids().await;
        if task_ids.is_empty() {
            return HashMap::new();
        }

        let mut rows: HashMap<String, TaskInfo> = match self.db.load_tasks_by_ids(&task_ids).await {
            Ok(tasks) => tasks.into_iter().map(|t| (t.task_id.clone(), t)).collect(),
            Err(e) => {
                log_info!("[manager] seeding tick: load_tasks_by_ids error: {}", e);
                return HashMap::new();
            }
        };

        Self::sample_seeder_uploads(&seeding_mgr, &task_ids).await;
        let deltas: Vec<(String, i64)> = seeding_mgr
            .unpersisted_uploads()
            .await
            .into_iter()
            .filter(|(id, _)| rows.contains_key(id))
            .collect();
        // 实时累计做种时长取内存值（`SeedingEntry` 里的墙钟累计）：UI 进度事件与
        // 限额求值都读这份，不依赖落库频率；DB 行里的值只是上次落库时的快照。
        let time_snapshot = seeding_mgr.seed_time_snapshot().await;
        for (id, secs) in &time_snapshot {
            if let Some(row) = rows.get_mut(id) {
                row.seeding_time_secs = *secs;
            }
        }
        // 时长只在「本 tick 本来就要写上传增量」或兜底到点时落库；零上传的空闲
        // 做种既无增量也未到点，`apply_seeding_tick` 对空输入直接返回、不碰 DB。
        let persist_times = self.seed_times_due(!deltas.is_empty());
        let times: &[(String, i64)] = if persist_times { &time_snapshot } else { &[] };
        match self.db.apply_seeding_tick(&deltas, times).await {
            Ok(totals) => {
                seeding_mgr.mark_uploads_persisted(&deltas).await;
                if persist_times {
                    self.mark_seed_times_persisted();
                }
                for (id, total) in totals {
                    if let Some(row) = rows.get_mut(&id) {
                        row.uploaded_bytes = total;
                    }
                }
            }
            Err(e) => log_info!("[manager] seeding tick persist error: {}", e),
        }

        *self
            .seed_row_totals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = rows
            .iter()
            .map(|(id, row)| (id.clone(), SeedRowTotals::of(row)))
            .collect();
        rows
    }

    /// Evaluate configured seeding limits for every active seeder.
    ///
    /// Uses the persisted cumulative `uploaded_bytes` / `downloaded_bytes` /
    /// `total_bytes` from the DB row so ratio limits are not under-counted
    /// across librqbit session resets. Per-task overrides（跟随全局/不限/
    /// 自定义）在此处解析为生效配置；组合方式与达标动作恒为全局值。
    #[cfg(feature = "bt")]
    async fn evaluate_seeding_limits(
        &self,
        rows: &HashMap<String, TaskInfo>,
    ) -> Vec<(String, SeedingStopReason)> {
        let Some(ref bt) = self.bt_session else {
            return Vec::new();
        };

        let global = SeedingLimitConfig {
            ratio_limit: self.bt_config.seed_ratio_limit,
            post_ratio_limit: self.bt_config.seed_post_ratio_limit,
            seed_time_limit_minutes: self.bt_config.seed_time_limit_minutes,
            inactive_time_limit_minutes: self.bt_config.seed_inactive_time_limit_minutes,
            operator: self.bt_config.seed_limit_operator,
            then_action: crate::bt_seeding::SeedingThenAction::parse(
                &self.bt_config.seed_then_action,
            ),
        };

        let seeding_mgr = bt.seeding_manager();
        let task_ids = seeding_mgr.active_task_ids().await;
        if task_ids.is_empty() {
            return Vec::new();
        }
        // 手动恢复（强制做种）的任务不受任何限制约束，只刷新上传活动。
        let exempt = match self.db.list_seed_limits_exempt_ids().await {
            Ok(ids) => ids,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load seed limits exemption",
                    &error,
                );
                HashSet::new()
            }
        };

        // Build per-task effective configs and live snapshots from DB totals.
        let mut resolved: HashMap<String, (SeedingLimitConfig, SeedingUploadSnapshot)> =
            HashMap::new();
        for task_id in &task_ids {
            let Some(handle) = seeding_mgr.get_handle(task_id).await else {
                continue;
            };
            let stats = handle.stats();
            let upload_speed_bps = stats
                .live
                .as_ref()
                .map(|l| (l.upload_speed.mbps * 1024.0 * 1024.0) as i64)
                .unwrap_or(0);

            let Some(t) = rows.get(task_id) else {
                continue;
            };

            let overrides = SeedLimitOverrides {
                ratio_limit_milli: t.seed_ratio_limit_milli,
                post_ratio_limit_milli: t.seed_post_ratio_limit_milli,
                seed_time_limit_minutes: t.seed_time_limit_minutes,
                inactive_time_limit_minutes: t.seed_inactive_time_limit_minutes,
            };
            resolved.insert(
                task_id.clone(),
                (
                    if exempt.contains(task_id) {
                        SeedingLimitConfig::default()
                    } else {
                        overrides.apply(&global)
                    },
                    SeedingUploadSnapshot {
                        total_uploaded: t.uploaded_bytes,
                        total_downloaded: t.downloaded_bytes,
                        total_size: t.total_bytes,
                        upload_speed_bps,
                    },
                ),
            );
        }

        seeding_mgr
            .evaluate_limits(|id| {
                resolved.get(id).copied().unwrap_or((
                    SeedingLimitConfig::default(),
                    SeedingUploadSnapshot::default(),
                ))
            })
            .await
    }

    /// 写入任务级做种限制覆盖（哨兵：-2 跟随全局、-1 不限、>=0 自定义；
    /// 比率为千分比）。比率/时长热生效：下一次做种求值 tick 即按新值判定，
    /// 无需重建会话或重新注册做种者。`upload_limit_bps`（B/s，0 = 不限）落库后
    /// 立即作用于会话里的句柄（下载 / 做种中当即按新速率上传）。
    pub async fn set_task_seed_limits(
        &self,
        task_id: &str,
        ratio_limit_milli: i64,
        post_ratio_limit_milli: i64,
        seed_time_limit_minutes: i64,
        inactive_time_limit_minutes: i64,
        upload_limit_bps: i64,
    ) {
        let saved = self
            .db
            .set_task_seed_limits(
                task_id,
                ratio_limit_milli,
                post_ratio_limit_milli,
                seed_time_limit_minutes,
                inactive_time_limit_minutes,
                upload_limit_bps,
            )
            .await;
        if let Err(e) = saved {
            log_info!("[manager] set_task_seed_limits {}: {}", task_id, e);
        } else {
            #[cfg(feature = "bt")]
            match self.db.load_task_by_id(task_id).await {
                Ok(Some(task)) => self.apply_task_bt_limits(&task).await,
                Ok(None) => {}
                Err(e) => log_info!("[manager] set_task_seed_limits {}: {}", task_id, e),
            }
        }
    }

    /// 修改 BT 任务的超级做种开关（BEP 16）。只在任务完整（做种）时实际生效，下载中
    /// 可提前设置。落库后若 BT 会话在，登记到会话并作用于已入册的句柄；否则下次启动 /
    /// 续种时烘焙。
    ///
    /// 返回 `Ok(false)` 表示任务不存在或不是 BT 任务。
    pub async fn set_task_super_seeding(
        &self,
        task_id: &str,
        enabled: bool,
    ) -> Result<bool, DbError> {
        let Some(task) = self.db.load_task_by_id(task_id).await? else {
            return Ok(false);
        };
        if !is_bt_url(&task.url) {
            return Ok(false);
        }
        self.db.set_task_super_seeding(task_id, enabled).await?;
        #[cfg(feature = "bt")]
        if let Some(bt) = &self.bt_session {
            bt.set_task_super_seeding(task_id, enabled).await;
        }
        Ok(true)
    }

    /// Appends a BEP 19 source without changing the torrent or its info hash.
    /// The source is applied to the current handle and carried across session rebuilds.
    ///
    /// # Errors
    /// The task is not a torrent, the URL is invalid, the list is full, or the live
    /// session or storage rejected the addition. Without a handle, success means saved.
    /// Consult [`Self::bt_status`] for the source's application state.
    #[cfg(feature = "bt")]
    pub async fn add_bt_web_seed(
        &mut self,
        task_id: &str,
        url: &str,
    ) -> Result<(), crate::bt_task_files::BtTaskOpError> {
        use crate::bt_config::MAX_WEB_SEEDS;
        use crate::bt_local_seed::is_web_seed_url;
        use crate::bt_task_files::BtTaskOpError;

        let url = url.trim();
        if !is_web_seed_url(url) {
            return Err(BtTaskOpError::InvalidArgument(
                "expected an absolute HTTP or HTTPS URL of at most 4096 bytes".to_owned(),
            ));
        }
        let task = self
            .db
            .load_task_by_id(task_id)
            .await?
            .filter(|task| is_bt_url(&task.url))
            .ok_or(BtTaskOpError::NotFound)?;
        let mut seeds = self.db.task_web_seeds(task_id).await?;
        let declared = if let Some(bytes) = self.db.load_torrent_file_bytes(task_id).await?
            && !bytes.is_empty()
        {
            librqbit::torrent_from_bytes(&bytes)
                .map_err(|error| {
                    BtTaskOpError::Operation(format!("torrent parse error: {error:#}"))
                })?
                .url_list
        } else if is_magnet(&task.url) {
            librqbit::Magnet::parse(&bt_downloader::normalize_magnet(&task.url))
                .map_err(|error| {
                    BtTaskOpError::Operation(format!("magnet parse error: {error:#}"))
                })?
                .web_seeds
        } else {
            Vec::new()
        };
        let urls: HashSet<_> = declared.iter().chain(&seeds).map(String::as_str).collect();
        if !urls.contains(url) && urls.len() >= MAX_WEB_SEEDS {
            return Err(BtTaskOpError::InvalidArgument(format!(
                "a torrent can have at most {MAX_WEB_SEEDS} web seeds"
            )));
        }
        if let Some(bt) = &self.bt_session {
            return bt.save_web_seed(&self.db, task_id, url, seeds).await;
        }
        if !seeds.iter().any(|seed| seed == url) {
            seeds.push(url.to_owned());
            self.db.set_task_web_seeds(task_id, &seeds).await?;
        }
        Ok(())
    }

    #[cfg(feature = "bt")]
    pub(super) async fn register_bt_web_seeds(&self, bt: &SharedBtSession, task_id: &str) {
        match self.db.task_web_seeds(task_id).await {
            Ok(seeds) => bt.register_web_seeds(task_id, seeds).await,
            Err(error) => log_info!("[manager] web seeds of {task_id} unavailable: {error:#}"),
        }
    }

    /// 做种从活动 / 排队落入停止原因之后调用（调用方先把刚停的 id 放进宽限）。
    /// 非零保留期顺带清理已完成记录；立即模式跳过去抖，否则刚停止的做种要等下一次
    /// 完成或重扫才消失。
    pub(super) async fn purge_after_seeding_stopped(&mut self) {
        if self.completed_record_retention_days == 0 {
            return;
        }
        self.purge_expired_completed_records(self.completed_record_retention_days < 0)
            .await;
    }

    /// Normalize seeding state left over from a previous session.
    ///
    /// 启动时会清掉 librqbit 的 session.json，上次会话的做种/排队行在重启后
    /// 没有任何真实 peer 连接。这里先把它们统一归一化为 `UserStopped` 并
    /// 清除持久化起始时间（崩溃安全底线；累计做种时长保留），再把被归一化
    /// 的任务列表返回——`bt_auto_reseed` 开启时由
    /// [`Self::auto_reseed_on_start`] 拿这批任务自动重新挂载做种，避免二次
    /// 查库。
    pub async fn reset_stale_seeding(&self) -> Vec<TaskInfo> {
        let mut stale = Vec::new();
        for status in [SEEDING_STATUS_ACTIVE, SEEDING_STATUS_QUEUED] {
            match self.db.load_tasks_with_seeding_status(status).await {
                Ok(t) => stale.extend(t),
                Err(e) => {
                    log_info!("[manager] load_tasks_with_seeding_status error: {}", e);
                    break;
                }
            }
        }
        // 原地收拢已落库的行；失败行不能作为「已归一化」的候选继续自动做种。
        let mut normalized = 0;
        for index in 0..stale.len() {
            let t = &stale[index];
            let short = t.task_id.get(..8).unwrap_or(&t.task_id);
            log_info!(
                "[manager] resetting stale seeding state for task {} to user-stopped",
                short
            );
            if let Err(error) = self
                .db
                .update_task_seeding_status(
                    &t.task_id,
                    crate::bt_seeding::SeedingStopReason::UserStopped.as_i32(),
                    crate::bt_seeding::SeedingStopReason::UserStopped.message(),
                )
                .await
            {
                crate::logger::report_error("download-manager", "persist task state", &error);
                continue;
            }
            self.sink.emit(EngineEvent::TaskProgress {
                task_id: t.task_id.clone(),
                status: t.status,
                downloaded_bytes: t.downloaded_bytes,
                total_bytes: t.total_bytes,
                speed: 0,
                file_name: t.file_name.clone(),
                save_dir: t.save_dir.clone(),
                url: t.url.clone(),
                error_message: String::new(),
                upload_speed_bps: 0,
                uploaded_bytes: t.uploaded_bytes,
                seeding_status: crate::bt_seeding::SeedingStopReason::UserStopped.as_i32(),
                seeding_message: crate::bt_seeding::SeedingStopReason::UserStopped
                    .message()
                    .to_string(),
                seeding_time_secs: t.seeding_time_secs,
            });
            stale.swap(normalized, index);
            normalized += 1;
        }
        stale.truncate(normalized);
        stale
    }

    /// 续种还没决定。写回排队做种，让过期查询和下一轮 [`Self::reset_stale_seeding`]
    /// 都能看到，直到自动续种被关掉，或某次挂载落成停止原因。返回没写上的 id。
    #[cfg(feature = "bt")]
    pub(super) async fn mark_pending_reseed(&self, ids: &[String]) -> Vec<String> {
        if ids.is_empty() {
            return Vec::new();
        }
        log_info!(
            "[manager] reseed deferred for {} task(s); queued until the next mount",
            ids.len()
        );
        let mut unmarked = Vec::new();
        for id in ids {
            if let Err(error) = self.db.set_task_seeding_queued(id).await {
                crate::logger::report_error("download-manager", "persist pending reseed", &error);
                unmarked.push(id.clone());
                continue;
            }
            self.emit_progress_from_db(id, 3, SEEDING_STATUS_QUEUED, SEEDING_QUEUED_MESSAGE, 0)
                .await;
        }
        unmarked
    }

    /// 启动自动续种（config `bt_auto_reseed`，默认开）：上次退出时仍在
    /// 做种/排队、且已完成（status=3）的任务，重启后自动重新挂载进
    /// librqbit 继续做种。挂载失败由 [`Self::spawn_reseed_from_disk`] 的
    /// 现有回退兜底（保持调用方写入的停止原因）；无可续任务时不创建 BT 会话。
    ///
    /// 返回没能写成排队做种的 id。空表示可以按保留期清理：明确关闭了自动续种，
    /// 或每个未决候选都已写成排队（查询会排除），或挂载已落成停止原因。
    /// 配置读取失败、会话创建失败时先写回排队，只把没写上的 id 返回。
    #[cfg(feature = "bt")]
    pub(super) async fn auto_reseed_on_start(&mut self, stale: Vec<TaskInfo>) -> Vec<String> {
        let candidates: Vec<TaskInfo> = stale.into_iter().filter(|t| t.status == 3).collect();
        let ids: Vec<String> = candidates.iter().map(|t| t.task_id.clone()).collect();
        let enabled = match self.db.get_config("bt_auto_reseed").await {
            Ok(value) => value.is_none_or(|v| v != "0" && v != "false"),
            Err(error) => {
                crate::logger::report_warning(
                    "download-manager",
                    "read automatic reseeding setting",
                    &error,
                );
                return self.mark_pending_reseed(&ids).await;
            }
        };
        if !enabled || candidates.is_empty() {
            return Vec::new();
        }
        if !self.bt_config.enabled {
            // 与运行中禁用 BT 一致：没有会话可挂，不能一直停在排队。
            for id in &ids {
                self.mark_session_released(id).await;
            }
            return Vec::new();
        }
        let stopped = crate::bt_seeding::SeedingStopReason::UserStopped;
        let mut unmarked = Vec::new();
        let mut unavailable = false;
        for mut task in candidates {
            let id = task.task_id.clone();
            let Some(admission) = self.reseed_admission(&id).await else {
                // Retain the future receipt across subsequent cleanup and restarts.
                unmarked.extend(self.mark_pending_reseed(std::slice::from_ref(&id)).await);
                continue;
            };
            if !unavailable
                && self.bt_session.is_none()
                && let Err(error) = self.ensure_bt_session().await
            {
                log_info!("[manager] auto reseed: BT session init failed: {error}");
                unavailable = true;
            }
            let Some(bt) = self.bt_session.clone() else {
                unmarked.extend(self.mark_pending_reseed(std::slice::from_ref(&id)).await);
                continue;
            };
            task.seeding_status = stopped.as_i32();
            task.seeding_message = stopped.message().to_string();
            if matches!(
                self.spawn_admitted_reseed(bt, &task, admission).await,
                ReseedStart::Unmarked
            ) {
                unmarked.push(id);
            }
        }
        unmarked
    }

    /// 「完成后自动做种」开关；读不到时按关闭处理。
    #[cfg(feature = "bt")]
    pub(super) async fn seed_on_completion(&self) -> bool {
        match self.db.get_config("bt_seed_enabled").await {
            Ok(value) => value.is_none_or(|v| v != "0"),
            Err(error) => {
                crate::logger::report_warning("download-manager", "read seeding setting", &error);
                false
            }
        }
    }

    /// 已完成任务的做种恢复：停止态（2..=7，用户暂停或限制达标）重新注册
    /// 为做种者，或在活动做种数达上限时进入做种队列。返回 `true` 表示该
    /// 任务按做种语义处理完毕（含失败提示），调用方不得再走普通恢复路径；
    /// `false` 表示任务不属于做种恢复场景。
    ///
    /// 因分享率 / 时长 / 不活跃限制（2 / 3 / 7）停止的任务，手动恢复即「强制做种」
    /// （对齐 qBittorrent 强制继续）：置 `seed_limits_exempt`，求值 tick 不再按
    /// 全局 / 任务级限制停它，直到用户再次停止做种（[`Self::pause_task_inner`]）；
    /// 否则同一条件下一个 tick 就会把刚恢复的任务停回去。标记落库，重启后的自动
    /// 续种同样生效。
    #[cfg(feature = "bt")]
    pub(super) async fn try_resume_seeding(&mut self, task_id: &str, task: &TaskInfo) -> bool {
        if task.status != 3 || !(2..=7).contains(&task.seeding_status) {
            return false;
        }
        let moving = self.bt_move_running(task_id);
        if !moving && self.bt_move_pending(task_id).await {
            return true;
        }
        let stopped_status = task.seeding_status;
        let stopped_message = task.seeding_message.as_str();
        let Some(admission) = self.reseed_admission(task_id).await else {
            self.emit_progress_from_db(task_id, 3, stopped_status, stopped_message, 0)
                .await;
            return true;
        };
        if [
            SeedingStopReason::RatioReached,
            SeedingStopReason::TimeReached,
            SeedingStopReason::InactiveTimeReached,
        ]
        .iter()
        .any(|reason| reason.as_i32() == stopped_status)
            && let Err(error) = self.db.set_task_seed_limits_exempt(task_id, true).await
        {
            crate::logger::report_error(
                "download-manager",
                "persist seed limits exemption",
                &error,
            );
        }
        if moving {
            // 搬完由搬移流程接回做种。
            if let Err(error) = self.mark_moving_seeder(task_id).await {
                crate::logger::report_error("download-manager", "persist seeding state", &error);
            }
            return true;
        }
        if self.defer_seeding_to_rebuild(task_id).await {
            return true;
        }
        // 重启后 BT 会话是惰性创建的——恢复做种前先把它拉起来。
        if self.bt_session.is_none()
            && let Err(e) = self.ensure_bt_session().await
        {
            log_info!(
                "[manager] resume_task {}: BT session init failed: {}",
                task_id,
                e
            );
            self.emit_progress_from_db(task_id, 3, stopped_status, stopped_message, 0)
                .await;
            return true;
        }
        let Some(bt) = self.bt_session.clone() else {
            // ensure_bt_session 成功后不可能为 None；防御性兜底。
            self.emit_progress_from_db(task_id, 3, stopped_status, stopped_message, 0)
                .await;
            return true;
        };
        // 恢复做种也是 BT 活动：结束「仅暂停任务保活」的空闲期。
        self.bt_paused_idle_since = None;
        let Some(handle) = bt.cached_handle(task_id).await else {
            // 重启后句柄丢失：从磁盘已有数据重新挂载（初检可能耗时数分钟，
            // 不能阻塞 actor），期间以排队做种态提示校验中。
            self.spawn_admitted_reseed(bt, task, admission).await;
            return true;
        };
        let seed_time_base = self.db.get_task_seeding_time(task_id).await.unwrap_or(0);
        let registration = bt
            .register_seeder(
                task_id,
                handle,
                task.uploaded_at_completion,
                0,
                seed_time_base,
            )
            .await;
        match registration {
            SeedingRegistration::Activated | SeedingRegistration::AlreadyPresent => {
                if let Err(e) = bt.resume_task(task_id).await {
                    // unpause 失败不得谎报做种中：回滚注册并保持停止态。
                    log_info!("[manager] resume_task {}: BT resume failed: {}", task_id, e);
                    if let Some(seed) = bt.unregister_seeder(task_id).await
                        && let Err(error) = self
                            .db
                            .settle_seeding(task_id, seed.seed_time_secs, seed.unpersisted_upload)
                            .await
                    {
                        crate::logger::report_error(
                            "download-manager",
                            "persist task state",
                            &error,
                        );
                    }
                    self.emit_progress_from_db(task_id, 3, stopped_status, stopped_message, 0)
                        .await;
                    return true;
                }
                if let Err(error) = self
                    .db
                    .set_task_seeding_active(task_id, chrono::Local::now().timestamp())
                    .await
                {
                    crate::logger::report_error(
                        "download-manager",
                        "persist seeding state",
                        &error,
                    );
                    if let Err(rollback_error) =
                        rollback_seeding_registration(&bt, &self.db, task_id).await
                    {
                        crate::logger::report_error(
                            "download-manager",
                            "roll back seeding activation",
                            &rollback_error,
                        );
                    }
                    return true;
                }
                self.emit_progress_from_db(task_id, 3, SEEDING_STATUS_ACTIVE, "", 0)
                    .await;
            }
            SeedingRegistration::Queued => {
                if let Err(error) = self.db.set_task_seeding_queued(task_id).await {
                    crate::logger::report_error(
                        "download-manager",
                        "persist seeding state",
                        &error,
                    );
                    if let Err(rollback_error) =
                        rollback_seeding_registration(&bt, &self.db, task_id).await
                    {
                        crate::logger::report_error(
                            "download-manager",
                            "roll back seeding activation",
                            &rollback_error,
                        );
                    }
                    return true;
                }
                self.emit_progress_from_db(
                    task_id,
                    3,
                    SEEDING_STATUS_QUEUED,
                    SEEDING_QUEUED_MESSAGE,
                    0,
                )
                .await;
            }
        }
        true
    }

    /// 把磁盘上已有的内容登记为「已完成 + 做种」的 BT 任务并立即开始做种（本机做种）。
    ///
    /// 数据校验与挂载走续种路径（[`Self::spawn_reseed_from_disk`]，BT runtime 上异步），
    /// 期间显示为排队做种并附校验说明；校验失败回退「用户停止」并附原因。选项见
    /// [`crate::bt_local_seed::LocalSeedOptions`]（不限制做种、超级做种、跳过哈希校验）。
    /// 用户显式发起，不受「任务完成后自动做种」全局开关约束。
    ///
    /// # Errors
    /// BT 被禁用、会话不可用或落库失败。
    #[cfg(feature = "bt")]
    pub async fn create_local_seed(
        &mut self,
        plan: crate::bt_local_seed::LocalSeedPlan,
        queue_id: String,
        options: crate::bt_local_seed::LocalSeedOptions,
    ) -> Result<String, crate::bt_local_seed::LocalSeedError> {
        use crate::bt_local_seed::LocalSeedError;
        if !self.bt_config.enabled {
            return Err(LocalSeedError::InvalidArgument(
                BT_DISABLED_MESSAGE.to_owned(),
            ));
        }
        let db_error =
            |error: crate::error::DbError| LocalSeedError::Operation(format!("{error:#}"));
        // 同一 info hash 已被别的任务持有（下载 / 做种，含纯磁力任务）：不重复创建。
        let new_hash = TorrentSource::TorrentFileBytes(plan.torrent_bytes.clone()).info_hash_hex();
        if let Some(new_hash) = new_hash {
            let (torrents, magnets) = self.db.list_bt_task_refs().await.map_err(db_error)?;
            for (id, name) in torrents {
                let Some(bytes) = self
                    .db
                    .load_torrent_file_bytes(&id)
                    .await
                    .map_err(db_error)?
                else {
                    continue;
                };
                if TorrentSource::TorrentFileBytes(bytes)
                    .info_hash_hex()
                    .as_deref()
                    == Some(new_hash.as_str())
                {
                    return Err(LocalSeedError::Duplicate { task_id: id, name });
                }
            }
            for (id, url, name) in magnets {
                if TorrentSource::Magnet(url).info_hash_hex().as_deref() == Some(new_hash.as_str())
                {
                    return Err(LocalSeedError::Duplicate { task_id: id, name });
                }
            }
        }
        let task_id = Uuid::now_v7().to_string();
        self.db
            .insert_task(
                &task_id,
                "torrent-file://local",
                &plan.file_name,
                &plan.save_dir,
                1,
                plan.total_bytes,
                "",
                &queue_id,
                "",
                3,
            )
            .await
            .map_err(db_error)?;
        self.db
            .update_task_directory(&task_id, plan.is_directory)
            .await
            .map_err(db_error)?;
        self.db
            .save_torrent_file_bytes(&task_id, &plan.torrent_bytes)
            .await
            .map_err(db_error)?;
        self.db
            .update_task_progress(&task_id, plan.total_bytes)
            .await
            .map_err(db_error)?;
        self.db
            .update_task_status(&task_id, 3, "")
            .await
            .map_err(db_error)?;
        if options.unlimited {
            self.db
                .set_task_seed_limits(&task_id, -1, -1, -1, -1, 0)
                .await
                .map_err(db_error)?;
        }
        if options.super_seeding {
            self.db
                .set_task_super_seeding(&task_id, true)
                .await
                .map_err(db_error)?;
        }
        let stopped = SeedingStopReason::UserStopped;
        self.db
            .update_task_seeding_status(&task_id, stopped.as_i32(), stopped.message())
            .await
            .map_err(db_error)?;
        let task = self
            .db
            .load_task_by_id(&task_id)
            .await
            .map_err(db_error)?
            .ok_or_else(|| LocalSeedError::Operation("local seed task vanished".to_owned()))?;
        self.sink
            .emit(EngineEvent::TaskChanged(Box::new(task.clone())));
        if options.skip_check {
            // 会话是惰性创建的：先拉起，免得「跳过校验」登记落空。
            if !self.defer_skip_check(&task_id) && self.bt_session.is_none() {
                self.ensure_bt_session().await.map_err(|error| {
                    LocalSeedError::Operation(format!("BT session init failed: {error}"))
                })?;
            }
            if let Some(bt) = &self.bt_session {
                bt.skip_next_check(&task_id).await;
            }
        }
        if !self.try_resume_seeding(&task_id, &task).await {
            return Err(LocalSeedError::Operation(
                "failed to start seeding".to_owned(),
            ));
        }
        Ok(task_id)
    }

    /// 应用重启后的做种恢复：句柄已丢失，把磁盘上的完成数据重新挂载进
    /// librqbit（paused 添加 + 完整性校验，见
    /// [`SharedBtSession::readd_for_seeding`]），校验通过后按活动做种上限
    /// 注册为做种者或排队。初检在 BT runtime 上异步执行，不阻塞 actor；
    /// 期间任务显示为排队做种（附校验说明），失败回退停止态并附原因。
    /// 中途崩溃残留的排队态由下次启动的 `reset_stale_seeding` 兜底。
    #[cfg(feature = "bt")]
    pub(super) async fn spawn_reseed_from_disk(
        &self,
        bt: Arc<SharedBtSession>,
        task: &TaskInfo,
    ) -> ReseedStart {
        let Some(admission) = self.reseed_admission(&task.task_id).await else {
            return ReseedStart::Unmarked;
        };
        self.spawn_admitted_reseed(bt, task, admission).await
    }

    #[cfg(feature = "bt")]
    async fn spawn_admitted_reseed(
        &self,
        bt: Arc<SharedBtSession>,
        task: &TaskInfo,
        mut admission: super::bt_rules::Admission,
    ) -> ReseedStart {
        let stopped_status = task.seeding_status;
        let stopped_message = task.seeding_message.clone();
        let task_id = task.task_id.clone();
        // 上次搬移没做完：数据位置未定，从旧目录挂载会让续搬时会话仍占着旧文件。保持排队。
        if self.bt_move_pending(&task_id).await {
            return if self.mark_pending_reseed(&[task_id]).await.is_empty() {
                ReseedStart::Started
            } else {
                ReseedStart::Unmarked
            };
        }
        // 做种同样经会话出口：续种挂回新会话时按它更新「链路」标签。
        self.publish_task_route(&task_id, self.bt_session_route.0, &self.bt_session_route.1)
            .await;

        // 数据源重建：.torrent 任务从 DB 取回种子字节，其余按 magnet 处理。
        let source = if is_magnet(&task.url) {
            TorrentSource::Magnet(task.url.clone())
        } else {
            let bytes = self
                .db
                .load_torrent_file_bytes(&task_id)
                .await
                .unwrap_or_default()
                .unwrap_or_default();
            if bytes.is_empty() {
                log_info!(
                    "[manager] reseed {}: no torrent bytes persisted, cannot re-add",
                    task_id
                );
                self.emit_progress_from_db(&task_id, 3, stopped_status, &stopped_message, 0)
                    .await;
                return ReseedStart::DecidedStop;
            }
            TorrentSource::TorrentFileBytes(bytes)
        };
        // 文件选择：completed 任务必然确认过；子集烘焙进 add options。
        let source = admission.source(source);
        let only_files = (!admission.indices.is_empty()).then(|| {
            admission
                .indices
                .into_iter()
                .map(|i| i.max(0) as usize)
                .collect::<Vec<_>>()
        });
        // parts 边车（完成时写下）：优先用它做种——选中文件按记录的最终
        // 路径打开、未选文件路由到边车 blob，不在 save_dir 重建任何占位
        // 文件，扁平化/重命名布局也能通过校验。缺失/损坏时回退到种子原路径（下面的 output_folder 推断仅在回退路径生效）。
        let parts_factory = match crate::bt_partfile::load_seed_factory(
            &crate::bt_partfile::sidecar_path(&self.app_data_dir, &task_id),
            std::path::Path::new(&task.save_dir),
        ) {
            Ok(f) => f,
            Err(e) => {
                log_info!(
                    "[manager] reseed {}: parts sidecar unusable ({}) — using original torrent paths",
                    task_id,
                    e
                );
                None
            }
        };
        // 回退路径（无边车）：完成时数据已从 staging 搬到 save_dir——多
        // 文件种子在 save_dir/<file_name>/ 下保留 torrent 相对布局，以该
        // 目录为 output_folder；单文件直接落在 save_dir。重命名过的单文件
        // 与 torrent 内部名不匹配，会在完整性校验处失败并附原因提示。
        let root = std::path::Path::new(&task.save_dir).join(&task.file_name);
        let output_folder = if root.is_dir() {
            root.to_string_lossy().into_owned()
        } else {
            task.save_dir.clone()
        };

        // 校验中提示：复用排队做种态（附说明），结束后被真实状态覆盖。
        if let Err(error) = self.db.set_task_seeding_queued(&task_id).await {
            crate::logger::report_error("download-manager", "persist task state", &error);
            return ReseedStart::Unmarked;
        }
        self.emit_progress_from_db(
            &task_id,
            3,
            SEEDING_STATUS_QUEUED,
            "verifying local data",
            0,
        )
        .await;

        let db = self.db.clone();
        let sink = self.sink.clone();
        let uploaded_at_completion = task.uploaded_at_completion;
        let options = self.bt_task_options(task);
        let upload_limit_bps = options.upload_limit_bps;
        bt.register_task_options(&task_id, options).await;
        self.register_bt_web_seeds(&bt, &task_id).await;
        // 在途登记与关停信号：会话重建（改监听类设置 / 禁用 BT）时，本任务不再向
        // 旧会话登记，由 `invalidate_bt_session` 在新会话上统一重新挂载。
        let reseed_guard = bt.begin_reseed(&task_id);
        let closing = bt.closing_token();
        let purge_tx = self.retention_purge_tx.clone();
        let grace = self.retention_grace.clone();
        let grace_period = self.retention_grace_period;
        bt.clone().runtime_handle().spawn(async move {
            let _reseed_guard = reseed_guard;
            let readd = tokio::select! {
                () = closing.cancelled() => return,
                result = bt.readd_for_seeding(
                    &task_id,
                    source,
                    output_folder,
                    only_files,
                    upload_limit_bps,
                    parts_factory,
                ) => result,
            };
            if closing.is_cancelled() {
                return;
            }
            match readd {
                Ok(handle) => {
                    // 校验窗口期删除的消费点：readd 期间（本地数据校验可长达
                    // 分钟级）用户删除任务时句柄尚未入 map，manager 只能写
                    // pending delete——此处必须消费，否则任务行已删、种子却
                    // 注册做种成幽灵条目（占做种位、阻止 BT 会话释放）。
                    // 句柄已在 readd 内 store：pending 若写得更晚，由 manager
                    // 删除路径的「二次检查」兜底消费，两侧合并闭合竞态窗口。
                    if let Some(del_files) = bt.take_pending_delete(&task_id).await {
                        log_info!(
                            "[manager] reseed {}: pending delete applied after local-data check (delete_files={})",
                            task_id,
                            del_files
                        );
                        if let Err(error) = bt.delete_task(&task_id, del_files).await {
                            crate::logger::report_error("download-manager", "delete reseed handle", &error);
                        }
                        return;
                    }
                    // 校验期间用户停止了做种：不再登记，句柄保持暂停，供下次恢复直接使用。
                    if let Ok(task) = db.load_task_by_id(&task_id).await
                        && !task.as_ref().is_some_and(super::bt_rebuild::wants_seeding)
                    {
                        return;
                    }
                    let seed_time_base = db.get_task_seeding_time(&task_id).await.unwrap_or(0);
                    let registration = bt
                        .register_seeder(
                            &task_id,
                            handle,
                            uploaded_at_completion,
                            0,
                            seed_time_base,
                        )
                        .await;
                    // 登记期间会话进入关停：做种表已被重建方读走或即将读到本任务
                    // （守卫仍在），不再写库，免得盖掉重建方的状态。
                    if closing.is_cancelled() {
                        return;
                    }
                    match registration {
                        SeedingRegistration::Activated | SeedingRegistration::AlreadyPresent => {
                            if let Err(e) = bt.resume_task(&task_id).await {
                                log_info!("[manager] reseed {}: unpause failed: {}", task_id, e);
                                if let Some(seed) = bt.unregister_seeder(&task_id).await
                                    && let Err(error) = db
                                        .settle_seeding(&task_id, seed.seed_time_secs, seed.unpersisted_upload)
                                        .await {
                                        crate::logger::report_error("download-manager", "persist task state", &error);
                                    }
                                // 写库前就进宽限：写完到发出停止帧之间的清理也不能删。
                                grace.hold([task_id.as_str()], grace_period);
                                if let Err(error) = db
                                    .update_task_seeding_status(
                                        &task_id,
                                        stopped_status,
                                        &stopped_message,
                                    )
                                    .await {
                                    crate::logger::report_error("download-manager", "persist task state", &error);
                                } else {
                                    request_retention_purge(&purge_tx);
                                }
                                emit_seeding_progress(
                                    &db,
                                    &sink,
                                    &task_id,
                                    stopped_status,
                                    &stopped_message,
                                )
                                .await;
                                return;
                            }
                            let confirmed = db
                                .confirm_reseed(
                                    &task_id,
                                    SEEDING_STATUS_ACTIVE,
                                    "",
                                    chrono::Local::now().timestamp(),
                                )
                                .await;
                            if !settle_reseed(&bt, &db, &task_id, confirmed).await {
                                return;
                            }
                            emit_seeding_progress(&db, &sink, &task_id, SEEDING_STATUS_ACTIVE, "")
                                .await;
                        }
                        SeedingRegistration::Queued => {
                            let confirmed = db
                                .confirm_reseed(
                                    &task_id,
                                    SEEDING_STATUS_QUEUED,
                                    SEEDING_QUEUED_MESSAGE,
                                    0,
                                )
                                .await;
                            if !settle_reseed(&bt, &db, &task_id, confirmed).await {
                                return;
                            }
                            // 写库前可能已被提升为做种中，上面的写入盖掉了它：按做种表补回。
                            let (status, message) = if bt.seeding_manager().is_seeding(&task_id).await
                            {
                                let confirmed = db
                                    .confirm_reseed(
                                        &task_id,
                                        SEEDING_STATUS_ACTIVE,
                                        "",
                                        chrono::Local::now().timestamp(),
                                    )
                                    .await;
                                if !settle_reseed(&bt, &db, &task_id, confirmed).await {
                                    return;
                                }
                                (SEEDING_STATUS_ACTIVE, "")
                            } else {
                                (SEEDING_STATUS_QUEUED, SEEDING_QUEUED_MESSAGE)
                            };
                            emit_seeding_progress(&db, &sink, &task_id, status, message).await;
                        }
                    }
                }
                Err(msg) => {
                    log_info!("[manager] reseed {}: {}", task_id, msg);
                    // 校验窗口期若有删除请求，torrent 已在 readd 失败路径中
                    // 移出会话——只需清掉挂起的 pending 条目（防残留）。
                    if let Some(delete_files) = bt.take_pending_delete(&task_id).await {
                        tracing::debug!(delete_files, "cleared pending deletion after reseed failed");
                    }
                    // 回退停止态：状态码保留原停止原因，说明换成失败原因。
                    // 写库前就进宽限：写完到发出停止帧之间的清理也不能删。
                    grace.hold([task_id.as_str()], grace_period);
                    if let Err(error) = db
                        .update_task_seeding_status(&task_id, stopped_status, &msg)
                        .await {
                        crate::logger::report_error("download-manager", "persist task state", &error);
                    } else {
                        request_retention_purge(&purge_tx);
                    }
                    emit_seeding_progress(&db, &sink, &task_id, stopped_status, &msg).await;
                }
            }
        });
        ReseedStart::Started
    }

    /// 「全部开始」的做种部分：只恢复 `UserStopped` 且文件仍在的已完成任务。
    /// 达分享率 / 时长 / 不活跃限制而停止的不纳入——恢复后下一次求值 tick
    /// 会立即再停，结果与不恢复等价，只多一轮状态抖动。全局「完成后自动做种」
    /// 关闭时（完成即落 UserStopped）整段跳过，免得全部开始把历史任务全拉起做种；
    /// BT 全局禁用时同样跳过（单任务恢复由 daemon 回报 BT 已禁用）。
    #[cfg(feature = "bt")]
    pub(super) async fn resume_user_stopped_seeds(&mut self) -> usize {
        if !self.bt_config.enabled {
            return 0;
        }
        if !self.seed_on_completion().await {
            return 0;
        }
        let stopped = match self
            .db
            .load_tasks_with_seeding_status(SeedingStopReason::UserStopped.as_i32())
            .await
        {
            Ok(tasks) => tasks,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load user-stopped seeds for resume all",
                    &error,
                );
                return 0;
            }
        };
        let mut resumed = 0;
        for task in stopped
            .into_iter()
            .filter(|task| task.status == 3 && !task.file_missing)
        {
            if self.try_resume_seeding(&task.task_id, &task).await {
                resumed += 1;
            }
        }
        resumed
    }
}
