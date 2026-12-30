//! 暂停、恢复、启动恢复与关停。

use super::CANCELLED_ERROR_MESSAGE;
use super::DownloadManager;
use super::FailedPause;
use super::QueuedTask;
use super::TaskDone;
use super::TaskDonePhase;
use super::deletion::wait_for_download_exit;
use super::is_bt_url;
use super::is_ed2k_url;
#[cfg(feature = "plugins")]
use super::log_pending_task_failure;
use super::run_registry::Stopped;
use crate::bt_seeding::SeedingStopReason;
use crate::downloader::outcome::WorkerOutcome;
use crate::error::DbError;
use crate::events::EngineEvent;
use crate::job::ProgressUpdate;
use crate::logger::log_info;
use crate::model::SEEDING_STATUS_ACTIVE;
use crate::model::SEEDING_STATUS_QUEUED;
use crate::model::TaskInfo;
use crate::net_failure::requires_manual_resume;
use crate::protocol_proxy::DownloadProtocol;
use std::collections::HashMap;
use std::collections::HashSet;
#[cfg(feature = "bt")]
use std::sync::Arc;
use tokio::sync::mpsc;

/// BT 会话正常关停就要数秒：tracker 不应答 `stopped` 时等 3 秒，随后落盘、删除端口映射
/// （至多 3 秒）、等监听端口释放（至多 2 秒），最后停防吸血泵。
pub(crate) const SESSION_STOP_BUDGET: std::time::Duration = std::time::Duration::from_secs(9);

/// 停机前写库的上限，算在等 worker 退出的时限之内：数据库卡住时仍要留时间给 worker。
const STOP_PREPARE_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

/// 引擎能否自行拉起任务：已完成的不能；只能由用户恢复的失败也不能，成品可能已在盘上，
/// 只是没能记录完成；定时未到的等它自己开始。
pub(super) fn may_auto_resume(task: &TaskInfo) -> bool {
    task.status != 3
        && !(task.status == 4 && (task.record_flv || requires_manual_resume(&task.error_message)))
        && task.properties.scheduled_at <= crate::auth::now_unix()
}

impl QueuedTask {
    /// 由 DB 行构造「恢复」队列项：请求上下文、分段数、音频轨等由
    /// `do_resume_task` 从 DB 重新读取，这里只带调度所需的最小字段。
    pub(super) fn for_resume(task: TaskInfo) -> Self {
        Self {
            task_id: task.task_id,
            url: task.url,
            save_dir: task.save_dir,
            file_name: task.file_name,
            segments: 0,
            is_resume: true,
            cookies: String::new(),
            referrer: String::new(),
            hint_file_size: 0,
            hls_hint: task.hls_hint,
            record_flv: task.record_flv,
            torrent_file_bytes: Vec::new(),
            proxy_url: task.proxy_url,
            user_agent: String::new(),
            initial_captured_user_agent: false,
            queue_id: task.queue_id,
            checksum: task.checksum,
            ignore_tls_errors: false,
            extra_headers: std::collections::HashMap::new(),
            selected_file_indices: Vec::new(),
            method: None,
            body: None,
            audio_url: None,
            resolver_plugin_id: String::new(),
            resolved: false,
            range_supported: false,
            resolver_item: String::new(),
            source_url: String::new(),
            resolver_patch: None,
        }
    }
}

impl DownloadManager {
    /// 变体 / 插件选择弹窗被用户取消：任务暂停（不发 `task.paused` webhook——这是关闭
    /// 弹窗而非点暂停），并照常以 `reason` 通知插件 `onCancel`（593#1）。
    #[cfg(feature = "plugins")]
    pub(super) async fn pause_after_selection_cancelled(
        &mut self,
        task_id: &str,
        reason: crate::plugin::CancelReason,
    ) {
        self.pause_task_silent(task_id).await;
        let Some(pm) = &self.plugin_manager else {
            return;
        };
        let url = match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) => task.url,
            Ok(None) => return,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load task for plugin cancel event",
                    &error,
                );
                return;
            }
        };
        pm.notify(crate::plugin::PluginEvent::Cancel {
            task_id: task_id.to_string(),
            url,
            reason,
        })
        .await;
    }

    /// 检查任务是否仍处于"可自动重试的 error(4)"状态，供 actor loop 在自动
    /// 重试前确认。如果用户已手动暂停/恢复/删除了该任务，返回 false 跳过重试。
    ///
    /// 关键：取消任务复用了 status=4（见 [`CANCELLED_ERROR_MESSAGE`]）。延迟
    /// 重试任务已 spawn 且无法 abort，若用户在延迟睡眠期间取消任务，actor loop
    /// 仍会收到重试信号。此处显式排除 error_message 为 "cancelled" 的任务，
    /// 防止用户明确取消的下载被自动重启。
    pub async fn is_task_in_error(&self, task_id: &str) -> bool {
        match self.db.load_task_by_id(task_id).await {
            Ok(task) => task.is_some_and(|t| {
                t.status == 4
                    && !t.record_flv
                    && t.error_message != CANCELLED_ERROR_MESSAGE
                    && !requires_manual_resume(&t.error_message)
            }),
            Err(error) => {
                crate::logger::report_warning(
                    "download-manager",
                    "check task retry eligibility",
                    &error,
                );
                false
            }
        }
    }

    /// Update global default segment count. 0 = defer to segment_advisor.
    pub fn set_default_segments(&mut self, v: i32) {
        self.global_default_segments = v;
    }

    /// 运行中任务被换出口重建连接时能否原样续传：跟随全局代理的普通 HTTP / FTP 任务，
    /// 且本任务已有分段行、Range 能力已验证（分段行只在确认可 Range 的多段下载中落库，
    /// 恢复时各段从 `start_byte + downloaded_bytes` 续传）。单流任务的续传能力不落库，
    /// 源站不支持 Range 时恢复会从 0 重下，一律不打断。HLS / DASH（含直播录制）与
    /// 插件解析任务恢复要重新解析、可能产生录制缺口，同样不打断。
    pub(super) async fn reconnect_preserves_progress(
        &self,
        task: &crate::model::TaskInfo,
    ) -> Result<bool, crate::error::DbError> {
        let url = task.url.as_str();
        if !task.proxy_url.is_empty()
            || !self
                .protocol_proxies
                .raw(DownloadProtocol::for_http_family(url, false))
                .is_empty()
            || !matches!(task.status, 1 | 5)
            || is_bt_url(url)
            || is_ed2k_url(url)
            || task.hls_hint
            || crate::url_kind::is_hls_url(url)
            || crate::url_kind::is_dash_url(url)
        {
            return Ok(false);
        }
        let id = task.task_id.as_str();
        if self.db.load_audio_url(id).await?.is_some()
            || !self.db.get_task_resolver(id).await?.is_empty()
            || !self.db.get_task_resolver_item(id).await?.is_empty()
        {
            return Ok(false);
        }
        Ok(self.db.get_task_range_verified(id).await?
            && !self.db.load_segments(id).await?.is_empty())
    }

    /// 修改某个任务的分段（线程）数。**已下进度完整保留**：只更新
    /// `tasks.segments`，不动分段行与磁盘临时文件。
    ///
    /// 活跃任务（下载中/准备中）会被**自动暂停 → 改配置 → 自动恢复**，让新
    /// 线程数立即生效，无需用户手动操作；非活跃任务（暂停/错误/等待）只改
    /// 配置，下次恢复时生效。恢复时 coordinator 从 DB 复用全部现有分段布局
    /// （各段从 `start_byte + downloaded_bytes` 续传，零重复下载、不浪费一次性
    /// token），新分段数作为并发上限（worker_cap）：增大 → 对现有段做 IDM 式
    /// 对半拆分逐步 ramp 到新数；减小 → 限制并发但现有段仍全部处理；
    /// 0（自动）→ 复用现有段布局。
    ///
    /// 返回 `Ok(true)` 表示已更新；`Ok(false)` 表示任务不存在或已完成
    /// （已完成任务改线程数无意义）。
    ///
    /// `segments <= 0` 表示恢复为「自动」（交回 segment_advisor）。
    pub async fn set_task_segments(
        &mut self,
        task_id: &str,
        segments: i32,
    ) -> Result<bool, crate::error::DbError> {
        if self.edit_jobs.is_running(task_id) {
            return Err(DbError::InvalidConfig("task edit is in progress".into()));
        }
        let task = match self.db.load_task_by_id(task_id).await? {
            Some(t) => t,
            None => return Ok(false),
        };
        // 已完成任务改线程数无意义，拒绝。
        if task.status == 3 {
            return Ok(false);
        }
        // 活跃 = 内存中有 spawn，或 DB 状态为下载中(1)/准备中(5)。
        let was_active = self.runs.is_active(task_id) || matches!(task.status, 1 | 5);
        let seg = if segments <= 0 { 0 } else { segments };

        // eD2K：线程数只是「同时连接的源数」上限，调度循环在每个调度点读取，交给运行中的
        // 任务即可热生效。暂停 → 恢复会丢掉全部已取得的上传槽与排队名次，并在重询冷却期内
        // 无法重新申请。
        #[cfg(feature = "ed2k")]
        if is_ed2k_url(&task.url) {
            self.db.update_task_segments(task_id, seg).await?;
            if let Some(queued) = self.queue.pending.get_mut(task_id) {
                queued.segments = seg;
            }
            let live = crate::ed2k::status::set_task_segments(task_id, seg);
            log_info!(
                "[manager] ed2k task {} 同时连接源数已改为 {}（running={}）",
                task_id,
                seg,
                live
            );
            return Ok(true);
        }

        // 活跃任务：先暂停当前 spawn（取消 + 落 paused），改配置后再恢复，
        // 让新 worker_cap 立即生效。全程在 current_thread actor 内串行，无竞态。
        // 静默暂停——这是实现细节，用户看到的是「改了线程数」，不是「暂停了」；
        // 也不结束该任务的 Boost。
        if was_active {
            self.pause_task_for_reconnect(task_id).await;
        }
        if let Err(e) = self.db.update_task_segments(task_id, seg).await {
            // 放弃恢复：任务停在暂停态。
            if was_active {
                self.abandon_reconnect_resume(task_id).await;
            }
            return Err(e);
        }
        // 排队项首次起跑不再读库。
        if let Some(queued) = self.queue.pending.get_mut(task_id) {
            queued.segments = seg;
        }
        log_info!(
            "[manager] task {} 分段数已改为 {}（进度保留，was_active={}）",
            task_id,
            seg,
            was_active
        );
        if was_active {
            self.resume_task(task_id).await;
        }
        Ok(true)
    }

    /// 挂着恢复请求的暂停（重建连接的 flush 窗口）：任务已转入停止中、库里是暂停态，
    /// 旧 writer 收尾后自动恢复。批量暂停 / 「全部暂停」/ 停止队列 / Boost 让位必须把它们当作
    /// 运行中处理（逐个走 `pause_task_silent` 撤销挂起的恢复），否则这次暂停被静默丢弃、
    /// TaskDone 后任务又被拉起。
    ///
    /// 改属性期间等着恢复的任务同样在内。
    pub fn pending_resume_task_ids(&self) -> Vec<String> {
        self.runs
            .iter_resuming()
            .map(|(task_id, _)| task_id)
            .chain(self.edit_resumes.keys())
            .cloned()
            .collect()
    }

    // -----------------------------------------------------------------------
    // Public task operations
    // -----------------------------------------------------------------------

    /// 启动序幕要询问「文件已存在」：让出并发槽（任务仍是活跃登记、
    /// 但不再计入容量），DB 状态落回 0，随后给排队中的任务腾位。世代不匹配
    /// （期间已暂停/删除/换代）的迟到通知忽略。
    pub(super) async fn on_decision_pending(&mut self, task_id: &str, generation: u64) {
        let Some(entry) = self
            .runs
            .active_mut(task_id)
            .filter(|entry| entry.generation == generation)
        else {
            return;
        };
        entry.awaiting_decision = true;
        match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) if task.status != 0 => {
                if let Err(error) = self.db.update_task_status(task_id, 0, "").await {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                } else {
                    self.emit_progress_from_db(task_id, 0, 0, "", 0).await;
                }
            }
            Ok(_) => {}
            Err(error) => {
                crate::logger::report_error("download-manager", "load task for await", &error);
            }
        }
        self.drain_queue().await;
        self.sync_queue_occupancy();
    }

    /// 「文件已存在」答复到达。仅处理仍挂起且世代匹配的任务（其间被暂停/删除的
    /// 迟到答复忽略）。取消 → 暂停；其余答复持久化为逐任务决定，任务回到队首
    /// 作为从未起跑过的任务重新起跑（序幕据决定执行，不再询问）。
    pub(super) async fn on_decision_ready(
        &mut self,
        task_id: &str,
        generation: u64,
        choice: crate::selection::FileExistsChoice,
    ) {
        if !self.runs.is_awaiting_decision(task_id, generation) {
            // 答复是这一轮的最后一份回执：其间被暂停的，停止中的登记由它释放。
            self.settle(
                task_id,
                generation,
                crate::downloader::outcome::WorkerOutcome::Cancelled,
            )
            .await;
            return;
        }
        let queue_id = self
            .runs
            .release(task_id)
            .map(|run| run.queue_id)
            .unwrap_or_default();
        match crate::file_exists::ExistsDecision::from_choice(choice) {
            None => {
                if let Err(error) = self.db.update_task_status(task_id, 2, "").await {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                    self.defer_pause(task_id, true);
                } else {
                    self.emit_progress_from_db(task_id, 2, 0, "", 0).await;
                    self.emit_paused_webhook(task_id).await;
                }
            }
            Some(decision) => {
                if let Err(error) = self.db.set_exists_decision(task_id, decision.as_db()).await {
                    self.fail_start(
                        task_id,
                        format!("persist file-exists decision: {error}"),
                        &queue_id,
                        false,
                    )
                    .await;
                } else {
                    match self.db.load_task_by_id(task_id).await {
                        Ok(Some(task)) => {
                            self.queue.pending.push_front(QueuedTask::for_resume(task));
                            self.broadcast_queue_positions();
                        }
                        Ok(None) => {}
                        Err(error) => {
                            crate::logger::report_error(
                                "download-manager",
                                "load task after file-exists decision",
                                &error,
                            );
                            self.fail_start(
                                task_id,
                                format!("database error: {error}"),
                                &queue_id,
                                false,
                            )
                            .await;
                        }
                    }
                }
            }
        }
        self.drain_queue().await;
        self.sync_queue_occupancy();
    }

    /// `auto_resume_on_start=true` 时恢复上次退出时处于下载中/准备中/排队的任务。
    /// 只恢复启动矫正时被复位的那批（不碰用户手动暂停的），跳过已停止队列，
    /// 并发上限与队列门控交给 `batch_resume` 的常规准入。
    pub(super) async fn auto_resume_on_start(&mut self, reset_ids: Vec<String>) {
        if reset_ids.is_empty() || !self.auto_resume_enabled().await {
            return;
        }
        let ids = self.startup_resume_candidates(&reset_ids).await;
        if ids.is_empty() {
            return;
        }
        log_info!(
            "[manager] auto_resume_on_start: resuming {} task(s)",
            ids.len()
        );
        self.batch_resume(&ids).await;
    }

    /// config `auto_resume_on_start` 是否开启（读失败按关闭处理）。
    pub(super) async fn auto_resume_enabled(&self) -> bool {
        match self.db.get_config("auto_resume_on_start").await {
            Ok(value) => value.as_deref() == Some("true"),
            Err(error) => {
                crate::logger::report_warning(
                    "download-manager",
                    "read startup resume setting",
                    &error,
                );
                false
            }
        }
    }

    /// 启动时可恢复的任务（保持 `ids` 顺序）：仍存在、未完成、所在队列运行中，
    /// BT 被禁用时跳过 BT 任务。
    pub(super) async fn startup_resume_candidates(&self, ids: &[String]) -> Vec<String> {
        let rows = match self.db.load_tasks_by_ids(ids).await {
            Ok(r) => r,
            Err(e) => {
                log_info!("[manager] startup resume: load error: {}", e);
                return Vec::new();
            }
        };
        let by_id: HashMap<&str, &TaskInfo> =
            rows.iter().map(|t| (t.task_id.as_str(), t)).collect();
        ids.iter()
            .filter(|id| {
                let Some(task) = by_id.get(id.as_str()) else {
                    return false;
                };
                if !may_auto_resume(task) || (!self.bt_config.enabled && is_bt_url(&task.url)) {
                    return false;
                }
                // 孤儿/空 queue_id 视作运行中（与 eligible_resume_task_ids 一致）。
                self.queue
                    .settings
                    .get(task.queue_id.as_str())
                    .map(|q| q.is_running)
                    .unwrap_or(true)
            })
            .cloned()
            .collect()
    }

    /// 用户显式暂停**单个**任务。会发 `task.paused` webhook。
    ///
    /// 批量路径（`batch_pause` / 队列停用 / Boost 让位 / 改线程数的暂停-恢复）
    /// 必须走 [`Self::pause_task_silent`]——设计明确要求全局暂停不触发通知，
    /// 否则千级批量任务会给用户连发一屏推送。
    pub async fn pause_task(&mut self, task_id: &str) {
        self.forget_auto_paused(&HashSet::from([task_id])).await;
        if self.edit_jobs.is_running(task_id) {
            self.edit_resumes.remove(task_id);
            self.forget_startup_resume(task_id).await;
            self.retry_unschedule(task_id);
            self.edit_jobs.cancel(task_id);
            self.reconcile_priority().await;
            return;
        }
        if self.browser_hosted_tasks.contains_key(task_id) {
            log_info!(
                "[manager] pause_task {}: ignoring pause for browser-hosted download",
                task_id
            );
            return;
        }
        self.pause_task_inner(task_id, true, true, false).await;
        // 搬移期间暂停只撤下登记，不经常规 Boost 守卫。
        self.reconcile_priority().await;
    }

    /// 内部/批量暂停：行为与 [`Self::pause_task`] 完全一致，只是不发 webhook。
    pub(super) async fn pause_task_silent(&mut self, task_id: &str) {
        self.pause_task_inner(task_id, false, true, false).await;
    }

    /// 只为重建下载连接的内部「暂停 → 恢复」（改线程数 / 换全局出口）：保留槽位，
    /// 且暂停 Boost 目标时**不**结束 Boost——用户没有暂停它，让位任务必须继续让位。
    /// 恢复请求在暂停时就挂上（`resume_requested`），
    /// 任务全程算作占用它的队列：唯一在途任务也不会发出 `queue.drained` / `queue.started`
    /// 误报边沿（见 [`Self::sync_queue_occupancy`]）。[`Self::reconcile_priority`] 同样把它
    /// 视作仍在途。调用方必须随后调用 resume；放弃恢复时调用
    /// [`Self::abandon_reconnect_resume`]。
    pub(super) async fn pause_task_for_reconnect(&mut self, task_id: &str) {
        self.pause_task_inner(task_id, false, false, true).await;
    }

    /// 放弃 [`Self::pause_task_for_reconnect`] 之后的恢复：撤销挂起的恢复请求，任务停在
    /// 暂停态；补做暂停时跳过的 drain 与队列占用重算，Boost 目标按 Boost 守卫结束 Boost。
    async fn abandon_reconnect_resume(&mut self, task_id: &str) {
        if let Some(pending) = self.runs.stopping_mut(task_id) {
            pending.resume_requested = false;
        }
        self.forget_startup_resume(task_id).await;
        self.drain_queue().await;
        if self.priority_task_id.as_deref() == Some(task_id) {
            self.clear_priority().await;
        }
        self.sync_queue_occupancy();
    }

    /// `reconnect`：见 [`Self::pause_task_for_reconnect`]。
    pub(super) async fn pause_task_inner(
        &mut self,
        task_id: &str,
        notify: bool,
        drain_freed_slot: bool,
        reconnect: bool,
    ) {
        let retry_reserved = self.retry.is_scheduled(task_id);
        if !reconnect {
            self.edit_resumes.remove(task_id);
            self.forget_startup_resume(task_id).await;
        }
        // 数据搬移期间任务已不在运行，搬完由搬移流程恢复原状态：只撤销会让它再跑起来的安排。
        // 改属性期间仍在排队的照常移出队列，否则改完就会起跑。
        let queued = !reconnect && self.queue.pending.iter().any(|q| q.task_id == task_id);
        if self.bt_move_running(task_id) && !queued {
            if !reconnect {
                self.retry_unschedule(task_id);
                let paused = self.pause_failed_task(task_id, retry_reserved).await;
                #[cfg(feature = "bt")]
                let paused = paused || self.stop_moving_seeder(task_id).await;
                if paused && notify {
                    self.emit_paused_webhook(task_id).await;
                }
                self.sync_queue_occupancy();
            }
            return;
        }
        self.clear_pending_resolve(task_id);
        self.retry_unschedule(task_id);
        if !reconnect {
            self.stop_uncommitted(task_id);
        }
        // 内部重建连接随即恢复：挂上恢复请求，队列占用不变。
        if reconnect && self.request_resume(task_id).await {
            return;
        }
        // A repeated pause while the previous generation is still flushing is
        // idempotent. Preserve an explicit notification request, but do not
        // publish the stale DB snapshot as a terminal paused frame.
        if let Some(pending) = self.runs.stopping_mut(task_id) {
            // 最后一次用户意图是暂停：撤销 flush 窗口内挂起的恢复请求。
            let released_slot = std::mem::replace(&mut pending.resume_requested, false);
            pending.notify |= notify;
            // 挂起的恢复一直占着槽位（[`RunRegistry::occupancy`]）；撤销后即让给排队任务，
            // 批删失败回滚时则由批量流程统一 drain。
            if released_slot && drain_freed_slot {
                self.drain_queue().await;
            }
            self.sync_queue_occupancy();
            return;
        }

        // Remove from pending queue if queued (not yet started).
        if let Some(pos) = self.queue.pending.iter().position(|q| q.task_id == task_id) {
            if let Err(error) = self.db.update_task_status(task_id, 2, "").await {
                crate::logger::report_error("download-manager", "persist task state", &error);
                self.sync_queue_occupancy();
                return;
            }
            self.queue.pending.remove(pos);
            // 广播更新后的队列位置
            self.broadcast_queue_positions();
            self.emit_progress_from_db(task_id, 2, 0, "", 0).await;
            if notify {
                self.emit_paused_webhook(task_id).await;
            }
            if !reconnect {
                self.sync_queue_occupancy();
            }
            return;
        }

        // 下载器已把库写成完成态、TaskDone 尚在队列中：保留 active 条目，
        // 让 TaskDone 以匹配世代走完成收尾，不得把已完成任务改写成暂停。
        // 没删成的任务 handle 已被删除取走，只能凭排队的回执认出。
        if (self
            .runs
            .active(task_id)
            .is_some_and(|e| e.handle.is_some())
            || self.committed_receipt_queued(task_id))
            && self
                .db
                .load_task_by_id(task_id)
                .await
                .is_ok_and(|t| t.is_some_and(|t| t.status == 3))
        {
            return;
        }

        // A real downloader must finish flushing before its paused progress
        // becomes authoritative. Placeholder entries used by off-actor
        // resolve have no writer and can still report immediately.
        if let Some(stopped) = self.runs.stop(task_id, notify, reconnect) {
            if reconnect && stopped == Stopped::Flushing {
                self.list_startup_resume(task_id).await;
            }
            // For BT tasks, explicitly pause the torrent in the session so
            // that the handle stays cached for fast resume.  This is a
            // no-op if the download loop already called session.pause on
            // cancellation detection, but covers edge cases (e.g. pause
            // during metadata resolution).
            #[cfg(feature = "bt")]
            if let Some(ref bt) = self.bt_session
                && let Err(error) = bt.pause_task(task_id).await
            {
                crate::logger::report_error("download-manager", "pause seeding task", &error);
                // 已取消的 worker 可能恰在 session.pause 途中摘掉句柄（典型是撤回未答复的
                // 文件选择）。最终暂停帧仍由匹配世代的 TaskDone 收尾；这里照常落库用户的暂停，
                // 不因句柄已消失而放弃。
            }

            if let Err(error) = self.db.update_task_status(task_id, 2, "").await {
                crate::logger::report_error("download-manager", "persist task state", &error);
                // 落库失败不代表 writer 已退出，不能让立即恢复跨过屏障。
                self.drain_queue().await;
                self.sync_queue_occupancy();
                return;
            }
            if stopped == Stopped::Idle {
                self.emit_progress_from_db(task_id, 2, 0, "", 0).await;
                if let Ok(Some(t)) = self.db.load_task_by_id(task_id).await {
                    self.send_segments_from_db(task_id, t.total_bytes).await;
                }
                if notify {
                    self.emit_paused_webhook(task_id).await;
                }
            }

            // A slot freed up — try to start queued tasks (skipped when the caller
            // is about to resume this very task and wants to keep the slot).
            if drain_freed_slot {
                self.drain_queue().await;
            }

            // Boost 守卫：若用户手动暂停了当前优先任务，取消 Boost 并恢复其他任务
            // （内部重建连接的暂停随即恢复，不算离场）。
            if !reconnect && self.priority_task_id.as_deref() == Some(task_id) {
                self.clear_priority().await;
            }
            // NOTE: do NOT call maybe_release_bt_session() here.
            //
            // The spawned task may still be running while it flushes progress.
            // Its TaskDone retires the stopping run and only then allows a
            // requested resume or BT session release.
            // 内部重建连接紧接着恢复（恢复路径自己重算占用）：此处不重算，免得无下载器的
            // 解析占位任务在暂停与恢复之间留出一次 `queue.drained` 边沿。
            if !reconnect {
                self.sync_queue_occupancy();
            }
            return;
        }

        // 上次暂停没写进库：运行登记已放掉，库里还是进行中，这次补写。
        // 等待补写终态的由那一份结果收尾；等着落成暂停的不必等定时器。
        let unsaved_pause = !reconnect
            && self
                .uncommitted
                .get(task_id)
                .is_none_or(|pending| pending.settles_paused())
            && self.park_ownerless_row(task_id).await;

        // 失败任务（可能正等待自动重试）：落 paused 才能让已排程的重试在到点时
        // 被 `is_task_in_error` 拦下（定时器本身不可取消），并结束本轮自动恢复周期。
        if unsaved_pause || self.pause_failed_task(task_id, retry_reserved).await {
            // 已写成并在此通知，补写不得再发一次。
            self.uncommitted.remove(task_id);
            if notify {
                self.emit_paused_webhook(task_id).await;
            }
            self.sync_queue_occupancy();
            return;
        }
        if !reconnect && self.await_deferred_pause(task_id, notify) {
            self.sync_queue_occupancy();
            return;
        }

        // Third branch: the task is a completed BT torrent that is seeding or
        // queued for a seeding slot. Pausing it must stop/dequeue the seeder,
        // settle its cumulative seeding time and persist the user-stopped
        // state without changing the overall completed status.
        if let Ok(Some(task)) = self.db.load_task_by_id(task_id).await
            && task.status == 3
        {
            match task.seeding_status {
                s if s == SEEDING_STATUS_ACTIVE || s == SEEDING_STATUS_QUEUED => {
                    #[cfg(feature = "bt")]
                    if let Some(ref bt) = self.bt_session {
                        if let Err(error) = bt.pause_task(task_id).await {
                            crate::logger::report_error(
                                "download-manager",
                                "pause seeding task",
                                &error,
                            );
                            return;
                        }
                        if let Some(seed) = bt.unregister_seeder(task_id).await
                            && let Err(error) = self
                                .db
                                .settle_seeding(
                                    task_id,
                                    seed.seed_time_secs,
                                    seed.unpersisted_upload,
                                )
                                .await
                        {
                            crate::logger::report_error(
                                "download-manager",
                                "persist task state",
                                &error,
                            );
                        }
                        // 让出的槽位立即给排队中的下一个做种者。
                        self.reconcile_seeding_slots().await;
                    }
                    if let Err(error) = self
                        .db
                        .update_task_seeding_status(
                            task_id,
                            SeedingStopReason::UserStopped.as_i32(),
                            SeedingStopReason::UserStopped.message(),
                        )
                        .await
                    {
                        crate::logger::report_error(
                            "download-manager",
                            "persist task state",
                            &error,
                        );
                        return;
                    }
                    // 重新挂载可能恰在上面摘除之后、写库之前登记了做种；写库之后它会自己撤下。
                    #[cfg(feature = "bt")]
                    if let Some(bt) = self.bt_session.clone()
                        && bt.unregister_seeder(task_id).await.is_some()
                    {
                        if let Err(error) = bt.pause_task(task_id).await {
                            crate::logger::report_error(
                                "download-manager",
                                "pause seeding task",
                                &error,
                            );
                        }
                        self.reconcile_seeding_slots().await;
                    }
                    log_info!(
                        "[manager] seeding stopped by pause request for task {}",
                        task_id.get(..8).unwrap_or(task_id)
                    );
                    // 用户再次停止做种：撤销手动恢复时的限制豁免，下次普通恢复重新受限制约束。
                    if let Err(error) = self.db.set_task_seed_limits_exempt(task_id, false).await {
                        crate::logger::report_error(
                            "download-manager",
                            "clear seed limits exemption",
                            &error,
                        );
                    }
                    self.emit_progress_from_db(
                        task_id,
                        3,
                        SeedingStopReason::UserStopped.as_i32(),
                        SeedingStopReason::UserStopped.message(),
                        0,
                    )
                    .await;
                    // 停止帧刚发出，记录先进宽限；task.paused 也要在删除前发出。
                    self.hold_retention_grace([task_id]);
                    if notify {
                        self.emit_paused_webhook(task_id).await;
                    }
                    self.purge_after_seeding_stopped().await;
                    self.sync_queue_occupancy();
                    return;
                }
                s if s == SeedingStopReason::UserStopped.as_i32() => {
                    // Already paused by the user — idempotent no-op.
                }
                _ => {}
            }
        }

        if notify {
            self.emit_paused_webhook(task_id).await;
        }
        self.sync_queue_occupancy();
    }

    /// 读回任务行并发一条 `task.paused`。
    pub(super) async fn emit_paused_webhook(&self, task_id: &str) {
        if let Ok(Some(task)) = self.db.load_task_by_id(task_id).await {
            let event =
                self.webhook_event_from_task(crate::model::WebhookEventKind::TaskPaused, &task);
            self.emit_task_event(event);
        }
    }

    // A paused import reserves capacity. An exhausted failure no longer owns
    // a slot; only resume (with admission), not pause, can reacquire one.
    async fn can_pause_failure(&self, id: &str) -> bool {
        if self.retry.is_scheduled(id) || self.runs.is_active(id) {
            return true;
        }
        match sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM drop_folder_receipts WHERE task_id=$1 AND bt=1 AND conflict=0 UNION ALL SELECT 1 FROM previous_import_tasks WHERE task_id=$1 AND bt=1",
        )
        .bind(id)
        .fetch_optional(self.db.pool())
        .await
        {
            Ok(row) => row.is_none(),
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "check failed import reservation",
                    &error,
                );
                false
            }
        }
    }

    /// 把失败任务（status 4）落为暂停并发进度帧；非失败任务返回 `false` 不做任何事。
    ///
    /// 撤销重试 = 取消定时器并让任务离开失败态：定时器可能刚好已到点、消息已在通道里，由
    /// `is_task_in_error` 拦下。同时结束本轮备用链路排程。
    async fn pause_failed_task(&mut self, task_id: &str, retry_reserved: bool) -> bool {
        match self.db.load_task_by_id(task_id).await {
            Ok(Some(task))
                if task.status == 4
                    && (retry_reserved || self.can_pause_failure(task_id).await) => {}
            Ok(_) => return false,
            Err(error) => {
                crate::logger::report_error("download-manager", "load task state", &error);
                return false;
            }
        }
        self.retry_unschedule(task_id);
        self.retry.take_failover(task_id);
        if let Err(error) = self.db.update_task_status(task_id, 2, "").await {
            crate::logger::report_error("download-manager", "persist task state", &error);
            return false;
        }
        self.emit_progress_from_db(task_id, 2, 0, "", 0).await;
        true
    }

    /// 搬移或改属性期间停止做种：搬完按库里的状态决定是否接回做种。
    #[cfg(feature = "bt")]
    async fn stop_moving_seeder(&mut self, task_id: &str) -> bool {
        match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) if super::bt_rebuild::wants_seeding(&task) => {}
            Ok(_) => return false,
            Err(error) => {
                crate::logger::report_error("download-manager", "load task state", &error);
                return false;
            }
        }
        let stopped = SeedingStopReason::UserStopped;
        if let Err(error) = self
            .db
            .update_task_seeding_status(task_id, stopped.as_i32(), stopped.message())
            .await
        {
            crate::logger::report_error("download-manager", "persist task state", &error);
            return false;
        }
        if let Err(error) = self.db.set_task_seed_limits_exempt(task_id, false).await {
            crate::logger::report_error("download-manager", "clear seed limits exemption", &error);
        }
        // 改属性不一定摘出会话，摘出之前也还在做种。
        if let Some(bt) = self.bt_session.clone()
            && let Some(seed) = bt.unregister_seeder(task_id).await
        {
            if let Err(error) = self
                .db
                .settle_seeding(task_id, seed.seed_time_secs, seed.unpersisted_upload)
                .await
            {
                crate::logger::report_error("download-manager", "persist seeding time", &error);
            }
            if let Err(error) = bt.pause_task(task_id).await {
                crate::logger::report_error("download-manager", "pause seeding task", &error);
            }
            self.reconcile_seeding_slots().await;
        }
        self.emit_progress_from_db(task_id, 3, stopped.as_i32(), stopped.message(), 0)
            .await;
        true
    }

    /// 改属性期间的恢复留到改完执行；已完成的写成排队做种，由编辑接回。返回是否正在改属性。
    pub(super) async fn defer_resume_to_edit(&mut self, task_id: &str) -> bool {
        if !self.edit_jobs.is_running(task_id) {
            return false;
        }
        self.resume_after_move(task_id).await;
        true
    }

    /// 记下搬移或改属性期间的恢复请求，结束后执行。
    async fn resume_after_move(&mut self, task_id: &str) {
        match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) if task.status == 3 => {
                self.resume_completed(task_id, &task).await;
                // 编辑途中才完成的任务，收尾靠它区分「用户要做种」与「编辑前已暂停」。
                #[cfg(feature = "bt")]
                if self.edit_jobs.is_running(task_id)
                    && !self.live_seeders(&[task_id.to_owned()]).await.is_empty()
                {
                    self.edit_resumes.insert(task_id.to_owned(), None);
                }
            }
            Ok(Some(task)) => self.hold_resume(task_id, task.queue_id).await,
            Ok(None) => {}
            Err(error) => {
                crate::logger::report_error("download-manager", "load moving task", &error);
            }
        }
    }

    pub(crate) fn take_relocation_rx(&mut self) -> Option<mpsc::UnboundedReceiver<String>> {
        self.relocation_rx.take()
    }

    /// 上次改目录没收拾完（日志还在），任务的文件不能动；读不到时按没收拾完处理。
    pub(super) async fn relocation_pending(&self, task_id: &str) -> bool {
        match self
            .db
            .get_config(&crate::task_edit::storage::MovePlan::journal_key(task_id))
            .await
        {
            Ok(journal) => journal.is_some(),
            Err(error) => {
                crate::logger::report_error("download-manager", "check unfinished move", &error);
                true
            }
        }
    }

    /// 上次改目录没收拾完时挡下恢复，返回是否挡下。后台正在比对残留的，比对完再恢复。
    pub(super) async fn hold_resume_for_relocation(&mut self, task_id: &str) -> bool {
        // 先看比对是否在跑再读日志：反过来，比对恰在两步之间结束时恢复会丢。
        let comparing = self.relocation_jobs.is_running(task_id);
        if !self.relocation_pending(task_id).await {
            return false;
        }
        log_info!("[manager] resume {task_id} blocked by unfinished storage move");
        if comparing
            && let Ok(Some(task)) = self.db.load_task_by_id(task_id).await
            && task.status != 3
        {
            self.hold_resume(task_id, task.queue_id).await;
        }
        self.sync_queue_occupancy();
        true
    }

    /// 登记搬移、改属性或残留比对结束后的恢复。
    pub(super) async fn hold_resume(&mut self, task_id: &str, queue_id: String) {
        self.edit_resumes.insert(task_id.to_owned(), Some(queue_id));
        self.list_startup_resume(task_id).await;
    }

    /// 旧 writer 还在退出时挂上恢复请求，返回是否挂上。
    pub(super) async fn request_resume(&mut self, task_id: &str) -> bool {
        let requested = self.runs.request_resume(task_id);
        if requested {
            self.list_startup_resume(task_id).await;
        }
        requested
    }

    /// 任务在库里是暂停、恢复请求只在内存：写进启动恢复名单，期间被强杀下次启动仍会恢复。
    /// 重新起跑（[`Self::claim_run`]）或被用户暂停时移出。
    pub(super) async fn list_startup_resume(&mut self, task_id: &str) {
        if self.listed_resumes.insert(task_id.to_owned())
            && let Err(error) = self.db.add_startup_resume(task_id).await
        {
            crate::logger::report_error("download-manager", "update startup resume list", &error);
        }
    }

    /// 后台比对结束：补上期间挂起的恢复；没收拾成的仍由日志挡着。
    pub(crate) async fn on_relocation_settled(&mut self, task_id: &str) {
        if !self.edit_jobs.is_running(task_id) && self.edit_resumes.remove(task_id).is_some() {
            self.resume_task_inner(task_id).await;
            // 残留没收拾成时恢复仍被挡下。
            self.reconcile_priority().await;
        }
        // 改目录前在做种的，收拾完接回。
        #[cfg(feature = "bt")]
        if !self.edit_jobs.is_running(task_id) && !self.relocation_pending(task_id).await {
            self.remount_orphan_seeder(task_id).await;
        }
        self.forget_startup_resume(task_id).await;
    }

    /// 任务已起跑、有了结果或被用户暂停：不再留在启动恢复名单里。仍在等数据收拾完的不动。
    pub(super) async fn forget_startup_resume(&mut self, task_id: &str) {
        if self.edit_resumes.contains_key(task_id) || !self.listed_resumes.contains(task_id) {
            return;
        }
        match self.db.drop_startup_resume(task_id).await {
            Ok(()) => {
                self.listed_resumes.remove(task_id);
            }
            Err(error) => crate::logger::report_error(
                "download-manager",
                "update startup resume list",
                &error,
            ),
        }
    }

    pub async fn resume_task(&mut self, task_id: &str) {
        if self.defer_resume_to_edit(task_id).await {
            return;
        }
        if let Err(error) = self.clear_task_schedule(task_id).await {
            crate::logger::report_error("task-edit", "clear schedule on manual resume", &error);
            return;
        }
        self.retry.begin_manual_cycle(task_id);
        self.resume_task_inner(task_id).await;
    }

    /// 自动重试路径专用：恢复任务但**不**重置自动重试计数。
    /// 与 resume_task 的区别仅在于不开启新的手动周期，
    /// 使累积计数得以持久到下次失败，从而正确触发重试上限与递增退避。
    pub async fn resume_task_auto(&mut self, task_id: &str) {
        if self.is_task_in_error(task_id).await {
            let attempt = self.retry.attempt(task_id);
            let message = match attempt {
                Some(attempt) => format!("自动重试下载（第 {attempt} 次）"),
                None => "备用链路重试下载".to_owned(),
            };
            if let Err(e) = crate::task_activity::record(
                &self.db,
                self.sink.as_ref(),
                task_id,
                "retry",
                message,
                Some(4),
            )
            .await
            {
                tracing::error!(task_id, error = %e, "failed to persist task auto retry");
            }
            self.resume_task_inner(task_id).await;
        }
    }

    pub(super) async fn resume_restarted_task(&mut self, task_id: &str, baseline: i64) {
        self.forget(task_id);

        // Route the explicit reset through the same FIFO as transfer progress.
        // A plain snapshot cannot distinguish this from an old DB checkpoint.
        if self
            .progress_tx
            .send(ProgressUpdate {
                task_id: task_id.to_owned(),
                downloaded_bytes: baseline,
                download_baseline: Some(baseline),
                status: 0,
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("restart progress receiver closed");
            return;
        }

        // 重新起飞，并下发全量快照——TaskProgress 字段不全，进度归零必须
        // 靠全量快照才能让 UI 看到。
        log_info!(
            "[manager] restart_missing_task_file {}: reset done, resuming",
            task_id
        );
        self.resume_task(task_id).await;
        self.send_tasks_snapshot().await;
    }

    pub(super) async fn recording_resume_allowed(&self, task_id: &str) -> bool {
        if self
            .after_commits
            .get(task_id)
            .is_some_and(|done| !done.is_cancelled())
            && self
                .db
                .recording_journal(task_id)
                .await
                .is_ok_and(|journal| journal.is_some())
        {
            return false;
        }
        if let Err(error) = crate::recording::journal::reconcile(&self.db, task_id).await {
            tracing::warn!(%error, %task_id, "recording delivery blocks resume");
            if self
                .db
                .load_task_by_id(task_id)
                .await
                .is_ok_and(|row| row.is_some_and(|t| matches!(t.status, 0 | 2 | 4)))
            {
                super::persist_task_failure(
                    task_id,
                    format!("{error}; remove only the task record to keep all recording files"),
                    &self.db,
                    &self.progress_tx,
                )
                .await;
            }
            return false;
        }
        true
    }

    pub(super) async fn resume_task_inner(&mut self, task_id: &str) {
        // 浏览器正在下载它：排进队列的话，归档完成后会被当成不能重放的任务改成失败。
        if self.browser_hosted_tasks.contains_key(task_id) {
            return;
        }
        if self.defer_resume_to_edit(task_id).await {
            return;
        }
        if self.bt_move_running(task_id) {
            log_info!(
                "[manager] resume {} waits: its data is being moved",
                task_id
            );
            self.resume_after_move(task_id).await;
            return;
        }
        if self.resume_uncommitted(task_id) {
            return;
        }
        // 排程中的自动重试已落地（或被手动恢复抢先），解除队列占用标记；恢复被挡下时也一样。
        self.retry_unschedule(task_id);
        // A failed rollback can outlive the move job. Recovery must settle the paths first.
        if self.hold_resume_for_relocation(task_id).await {
            return;
        }
        if self.request_resume(task_id).await {
            return;
        }

        if self.runs.is_active(task_id) {
            // A task can be in active_tokens but already failed in the DB:
            // this happens when the download task has finished (status=4
            // written to DB) but the done_tx hasn't been consumed by the
            // actor loop yet.  If we silently return here, the user's retry
            // request is dropped and the task stays stuck in error state.
            //
            // Detect this race: if DB status is error (4), force-remove the
            // stale entry so the resume proceeds. The stale done_tx will be
            // harmlessly ignored because the new spawn increments the
            // generation counter, making the old generation mismatch in
            // on_task_done.
            // 完成态（3）同样是终态残留，但完成收尾（插件后处理 / webhook）还在
            // done 通道里，且完成任务不可再恢复（见 `resume_completed`）：保留条目、忽略。
            // resolve 占位期间 DB 仍是 error(4)/paused：不是终态残留，重复恢复直接忽略，
            // 否则会移除占位并再起一个并发 resolve。
            if self.has_pending_resolve(task_id) {
                return;
            }
            let is_failed = match self.db.load_task_by_id(task_id).await {
                Ok(task) => task.is_some_and(|t| t.status == 4),
                Err(error) => {
                    crate::logger::report_error(
                        "download-manager",
                        "check active task before resume",
                        &error,
                    );
                    return;
                }
            };
            if !is_failed {
                return; // still active, or completion pending — do not interrupt
            }
            log_info!(
                "[manager] resume_task {}: stale active_tasks entry (failed in DB) — force-removing",
                task_id
            );
            self.runs.release(task_id);
            // Do NOT drain_queue here — we are about to occupy the freed slot.
        }

        // Also check if already in the pending queue.
        if self.queue.pending.iter().any(|q| q.task_id == task_id) {
            return;
        }

        if !self.recording_resume_allowed(task_id).await {
            return;
        }

        // Load task once and reuse for both the is_bt check and the queue entry.
        let task_row = match self.db.load_task_by_id(task_id).await {
            Ok(task) => task,
            Err(error) => {
                crate::logger::report_error("download-manager", "load task before resume", &error);
                return;
            }
        };

        if let Some(task) = &task_row
            && self.resume_completed(task_id, task).await
        {
            return;
        }

        let is_bt = task_row
            .as_ref()
            .map(|t| is_bt_url(&t.url))
            .unwrap_or(false);
        let queue_id = task_row
            .as_ref()
            .map(|t| t.queue_id.clone())
            .unwrap_or_default();

        if is_bt || (self.has_capacity() && self.has_queue_capacity(&queue_id)) {
            self.do_resume_task(task_id).await;
            // If do_resume_task failed early (e.g. BT session init), drain
            // the queue so pending tasks can proceed.
            self.drain_queue().await;
        } else {
            log_info!(
                "[manager] queuing resume for task {} (active={}, max={}, queue={})",
                task_id,
                self.runs.active_len(),
                self.max_concurrent,
                queue_id
            );
            if let Some(t) = task_row {
                self.queue_resume(t).await;
            }
        }
        // 恢复即重新占用队列——不登记的话下次清空不会触发 `queue.drained`。
        self.sync_queue_occupancy();
    }

    /// 先取消整批，再以同一个截止时间等待退出；清理必须读取停写后的名字。
    pub(super) async fn stop_batch_downloads<'a>(
        &mut self,
        task_ids: &'a [String],
        deadline: tokio::time::Instant,
    ) -> HashSet<&'a str> {
        let mut handles = Vec::new();
        for task_id in task_ids {
            #[cfg(feature = "bt")]
            self.integrity_checks.cancel(task_id);
            self.file_hash_jobs.cancel(task_id);
            self.relocation_jobs.cancel(task_id);
            // 删除可能失败并留下暂停的任务，重启或迟到的插件解析都不得把它拉起来。
            self.forget_startup_resume(task_id).await;
            self.clear_pending_resolve(task_id);
            self.retry_unschedule(task_id);
            self.stop_uncommitted(task_id);
            if let Some(handle) = self.runs.discard(task_id) {
                handles.push((task_id.as_str(), handle));
            }
        }
        let mut timed_out = HashSet::new();
        for (task_id, mut handle) in handles {
            let wait =
                wait_for_download_exit(&mut handle, deadline, "wait for batch deleted download");
            if self.receipts.collect_while(wait).await {
                timed_out.insert(task_id);
                self.runs.restore_worker(task_id, handle);
            }
        }
        timed_out
    }

    /// Batch resume multiple tasks.  Pre-loads all task info in one DB query
    /// to avoid N+1 queries, then processes each with the cached data.
    ///
    /// 批量事件契约：循环内不逐任务广播——排队任务统一批量落库 pending 后，
    /// 尾部一次 [`EngineEvent::QueuePositionsChanged`] + 一次
    /// [`EngineEvent::TasksSnapshot`]，N 任务恒定常数条消息（此前为 2N 条）。
    pub async fn batch_resume(&mut self, task_ids: &[String]) {
        if task_ids.is_empty() {
            return;
        }

        // Batch-load all task info to avoid N separate DB queries.
        let task_map: HashMap<String, TaskInfo> = match self.db.load_tasks_by_ids(task_ids).await {
            Ok(tasks) => tasks.into_iter().map(|t| (t.task_id.clone(), t)).collect(),
            Err(e) => {
                log_info!("[manager] batch_resume: load_tasks_by_ids error: {}", e);
                // Fallback to per-task queries.
                for tid in task_ids {
                    self.resume_task(tid).await;
                }
                return;
            }
        };

        // 收集进入 pending_queue 排队的任务，循环后统一落库/广播。
        let mut queued: Vec<String> = Vec::new();
        for tid in task_ids {
            if let Some(task_row) = task_map.get(tid.as_str()) {
                // 批量恢复 / 全部恢复不得静默重放非 GET 表单请求，避免耗尽一次性/限次配额；
                // 用户需单条确认后再手动重试。
                if !task_row.request_method.is_empty() {
                    log_info!(
                        "[manager] batch_resume: skipping non-GET ({}) task {}",
                        task_row.request_method,
                        tid
                    );
                    continue;
                }
                if self.resume_task_with_row(tid, task_row.clone()).await {
                    queued.push(tid.clone());
                }
            }
        }
        if !queued.is_empty() {
            // 快照按 DB 生成：排队任务必须持久化为 pending(0)，否则尾部
            // 快照会把它们回显成 paused。
            if let Err(e) = self.db.update_tasks_status_batch(&queued, 0).await {
                crate::logger::report_error(
                    "download-manager",
                    "persist resumed pending tasks",
                    &e,
                );
                let failed_ids: HashSet<&str> = queued.iter().map(String::as_str).collect();
                self.queue
                    .pending
                    .retain(|queued| !failed_ids.contains(queued.task_id.as_str()));
                self.sync_queue_occupancy();
                self.broadcast_queue_positions();
                self.send_tasks_snapshot().await;
                return;
            }
            // 还没写成的旧结果作废，否则补写会盖掉排队态。
            for task_id in &queued {
                self.uncommitted.remove(task_id);
            }
            self.broadcast_queue_positions();
        }
        self.sync_queue_occupancy();
        self.send_tasks_snapshot().await;
    }

    /// 完成态任务的「继续」只有一种含义：BT 停止做种后恢复做种。其余完成态一律
    /// 忽略（不改库、不发事件）——普通恢复流水线会把已完成的文件从头重下（#935），
    /// 任何宿主 / 客户端直接调 resume 都不得触发；同一记录的缺失文件重下走
    /// [`Self::restart_missing_task_file`]。
    /// 返回 `true` 表示任务是完成态且已处理完毕，调用方不得再走普通恢复路径。
    async fn resume_completed(&mut self, task_id: &str, task: &TaskInfo) -> bool {
        if task.status != 3 {
            return false;
        }
        #[cfg(feature = "bt")]
        if self.try_resume_seeding(task_id, task).await {
            return true;
        }
        log_info!(
            "[manager] resume_task {}: completed task — ignored (use redownload instead)",
            task_id
        );
        true
    }

    /// Resume a task using a pre-loaded TaskInfo row (avoids redundant DB query).
    ///
    /// 返回 `true` = 任务已进入 `pending_queue` 排队。本函数不发任何事件：
    /// 状态持久化与广播由调用方 [`Self::batch_resume`] 在循环后统一完成。
    async fn resume_task_with_row(&mut self, task_id: &str, task_row: TaskInfo) -> bool {
        // 同 `resume_task_inner`。
        if self.browser_hosted_tasks.contains_key(task_id) {
            return false;
        }
        if self.bt_move_running(task_id) {
            log_info!(
                "[manager] resume {} waits: its data is being moved",
                task_id
            );
            self.resume_after_move(task_id).await;
            return false;
        }
        if self.resume_uncommitted(task_id) {
            return false;
        }
        self.retry_unschedule(task_id);
        // 与单任务恢复一致：提前开始即用掉定时，否则之后改属性会按旧定时停下它。
        if let Err(error) = self.clear_task_schedule(task_id).await {
            crate::logger::report_error("task-edit", "clear schedule on batch resume", &error);
            return false;
        }
        if self.hold_resume_for_relocation(task_id).await {
            return false;
        }
        // 批量手动 resume 与单任务 resume_task 语义对齐：用户手动恢复应重置
        // 自动重试计数，给一个全新的重试配额。否则一个已耗尽配额的任务被批量
        // 恢复后，下次可重试错误会立刻命中"已耗尽"分支、停在 error，与单任务
        // 手动恢复行为不一致（BUG-BATCH-RESUME-NO-RETRY-RESET）。
        self.retry.begin_manual_cycle(task_id);
        if self.request_resume(task_id).await {
            return false;
        }

        if self.runs.is_active(task_id) {
            if self.has_pending_resolve(task_id) {
                return false;
            }
            // 与 resume_task_inner 一致：只摘除失败态（4）残留；完成态（3）的
            // 完成收尾仍在 done 通道里，保留条目并忽略。
            if task_row.status != 4 {
                return false; // still active, or completion pending — do not interrupt
            }
            log_info!(
                "[manager] resume_task {}: stale active_tasks entry (failed in DB) — force-removing",
                task_id
            );
            self.runs.release(task_id);
        }

        if self.queue.pending.iter().any(|q| q.task_id == task_id) {
            return false;
        }

        if self.resume_completed(task_id, &task_row).await {
            return false;
        }

        let is_bt = is_bt_url(&task_row.url);
        let queue_id = task_row.queue_id.clone();

        if is_bt || (self.has_capacity() && self.has_queue_capacity(&queue_id)) {
            self.do_resume_task(task_id).await;
            self.drain_queue().await;
            false
        } else {
            log_info!(
                "[manager] queuing resume for task {} (active={}, max={}, queue={})",
                task_id,
                self.runs.active_len(),
                self.max_concurrent,
                queue_id
            );
            self.queue
                .pending
                .push_back(QueuedTask::for_resume(task_row));
            true
        }
    }

    /// Batch pause multiple tasks.
    ///
    /// 与逐任务 [`Self::pause_task`] 循环语义等价，但为大批量（任务组/停止
    /// 队列/全局暂停）消除逐任务事件风暴：
    /// - 排队中的任务：批量摘除 + 单次批量落库 paused，不逐任务发事件；
    ///   先摘排队再暂停活跃——顺序反了会让 pause 触发的 drain_queue 把
    ///   仍在排队的任务顶进刚释放的槽位；
    /// - 活跃任务：仍逐个走 [`Self::pause_task_silent`]（取消令牌/BT 会话/Boost
    ///   守卫/分段快照），数量受并发上限约束；批量语义不发 `task.paused`
    ///   webhook——那是通知风暴的定义；
    /// - 尾部一次 [`EngineEvent::QueuePositionsChanged`] + 一次
    ///   [`EngineEvent::TasksSnapshot`] 取代逐任务广播。
    pub async fn batch_pause(&mut self, task_ids: &[String]) {
        self.batch_pause_impl(task_ids, true, FailedPause::RetryPending)
            .await;
    }

    /// 用户显式选中任务的批量暂停：与 [`Self::batch_pause`] 相同，但选中的**任何**
    /// 失败任务都落为暂停（与单任务 [`Self::pause_task`] 一致），而不只是等待自动
    /// 重试的那些。
    pub async fn pause_selected(&mut self, task_ids: &[String]) {
        self.batch_pause_impl(task_ids, true, FailedPause::Any)
            .await;
    }

    /// 「全部暂停」语义：停下一切。与 [`Self::batch_pause`] 的区别仅在 Boost：
    /// 优先任务被暂停时，Boost 让位暂停的任务保持暂停（丢弃登记），而不是被
    /// 恢复——否则用户点全部暂停反而会拉起一批任务。
    pub async fn batch_pause_all(&mut self, task_ids: &[String]) {
        self.stop_all_uncommitted();
        #[cfg(feature = "plugins")]
        for pending in self.pending_failure_diagnostics.values_mut() {
            pending.retry_revoked = true;
        }
        self.batch_pause_impl(task_ids, false, FailedPause::RetryPending)
            .await;
    }

    async fn batch_pause_impl(
        &mut self,
        task_ids: &[String],
        restore_boost_paused: bool,
        failed_scope: FailedPause,
    ) {
        // 停下优先任务后可能恢复同队列的让位任务：中间的空档不能误报「队列完成」。
        let held = std::mem::replace(&mut self.queue.occupancy_held, true);
        self.batch_pause_inner(task_ids, restore_boost_paused, failed_scope)
            .await;
        self.queue.occupancy_held = held;
        self.sync_queue_occupancy();
    }

    async fn batch_pause_inner(
        &mut self,
        task_ids: &[String],
        restore_boost_paused: bool,
        failed_scope: FailedPause,
    ) {
        if task_ids.is_empty() {
            return;
        }
        // 等待补写的完成不在下面任何一份名单里。
        for task_id in task_ids {
            self.stop_uncommitted(task_id);
            // 仍登记在 `edit_resumes` 的由下面的逐个暂停撤下。
            self.forget_startup_resume(task_id).await;
        }
        let idset: HashSet<&str> = task_ids.iter().map(|s| s.as_str()).collect();
        // 优先任务在本批内：先摘掉 Boost 登记，避免 pause_task_inner 的 Boost
        // 守卫在循环中途无条件恢复 auto-paused 任务（其中可能正属于刚停止的队列）。
        let boost_released: Option<Vec<String>> = if self
            .priority_task_id
            .as_deref()
            .is_some_and(|p| idset.contains(p))
        {
            Some(
                self.release_priority_for_batch(|id| restore_boost_paused && !idset.contains(id))
                    .await,
            )
        } else {
            self.forget_auto_paused(&idset).await;
            None
        };
        let queued: Vec<String> = self
            .queue
            .pending
            .iter()
            .filter(|e| idset.contains(e.task_id.as_str()))
            .map(|e| e.task_id.clone())
            .collect();
        if !queued.is_empty() {
            self.queue
                .pending
                .retain(|e| !idset.contains(e.task_id.as_str()));
            for tid in &queued {
                self.clear_pending_resolve(tid);
            }
            if let Err(e) = self.db.update_tasks_status_batch(&queued, 2).await {
                log_info!("[manager] batch_pause: persist paused error: {}", e);
                // 已移出队列：稍后补写成暂停，不能一直显示「等待中」。
                for task_id in &queued {
                    self.defer_pause(task_id, false);
                }
            }
        }
        let active: Vec<String> = self
            .runs
            .active_ids()
            .filter(|id| idset.contains(id.as_str()))
            .cloned()
            .collect();
        for tid in &active {
            self.pause_task_silent(tid).await;
        }
        // 重建连接 flush 窗口内的任务（见 `pending_resume_task_ids`）：暂停 = 撤销挂起的恢复。
        let reconnecting: Vec<String> = self
            .pending_resume_task_ids()
            .into_iter()
            .filter(|id| idset.contains(id.as_str()))
            .collect();
        for tid in &reconnecting {
            self.pause_task_silent(tid).await;
        }
        // 做种/排队做种的任务（status=3）既不在 pending_queue 也不在
        // active_tasks，单独收集，逐个走 pause_task_silent 的做种分支
        // （停止做种 → UserStopped）。
        #[cfg(feature = "bt")]
        let seeding = self.seeding_task_ids(&idset).await;
        #[cfg(not(feature = "bt"))]
        let seeding: Vec<String> = Vec::new();
        for tid in &seeding {
            self.pause_task_silent(tid).await;
        }
        // `reconnecting` 不算已处理：改属性期间等着恢复的可能是失败任务，还要撤下它的自动重试。
        let handled: HashSet<&str> = queued
            .iter()
            .chain(&active)
            .chain(&seeding)
            .map(String::as_str)
            .collect();
        let candidates: Vec<&str> = idset
            .iter()
            .copied()
            .filter(|id| !handled.contains(id))
            .collect();
        let failed_paused = self.pause_failed_batch(&candidates, failed_scope).await;
        let unsaved_paused = self.park_ownerless_batch(&candidates).await;
        if let Some(paused) = boost_released {
            if restore_boost_paused {
                self.restore_boost_paused_after_batch(paused, &idset).await;
                self.persist_boost().await;
            } else {
                log_info!(
                    "[manager] batch_pause_all: boost cancelled, {} auto-paused task(s) stay paused",
                    paused.len()
                );
            }
            self.broadcast_queue_positions();
            self.sink.emit(EngineEvent::PriorityTaskChanged {
                priority_task_id: String::new(),
                auto_paused_count: 0,
            });
        } else if queued.is_empty()
            && active.is_empty()
            && reconnecting.is_empty()
            && seeding.is_empty()
            && !failed_paused
            && !unsaved_paused
        {
            return; // 全员本就非活跃非排队非做种非失败：保持既往完全无操作、无广播。
        }
        if !queued.is_empty() {
            self.broadcast_queue_positions();
        }
        self.send_tasks_snapshot().await;
    }

    /// `ids` 中应做种的任务。以库为准：校验中或会话重建期间的不在会话的做种表里。
    #[cfg(feature = "bt")]
    async fn seeding_task_ids(&self, ids: &HashSet<&str>) -> Vec<String> {
        let mut seeding = Vec::new();
        for status in [SEEDING_STATUS_ACTIVE, SEEDING_STATUS_QUEUED] {
            match self.db.load_tasks_with_seeding_status(status).await {
                Ok(tasks) => seeding.extend(
                    tasks
                        .into_iter()
                        .filter(|task| task.status == 3 && ids.contains(task.task_id.as_str()))
                        .map(|task| task.task_id),
                ),
                Err(error) => {
                    crate::logger::report_error("download-manager", "load seeding tasks", &error);
                }
            }
        }
        seeding
    }

    /// 上次暂停没写进库的任务（见 [`Self::park_ownerless_row`]）。返回是否有任务被暂停。
    async fn park_ownerless_batch(&mut self, candidates: &[&str]) -> bool {
        let ids: Vec<String> = candidates
            .iter()
            .filter(|id| {
                self.uncommitted
                    .get(**id)
                    .is_none_or(|pending| pending.settles_paused())
            })
            .map(|id| (*id).to_owned())
            .collect();
        if ids.is_empty() {
            return false;
        }
        let rows = match self.db.load_tasks_by_ids(&ids).await {
            Ok(rows) => rows,
            Err(error) => {
                crate::logger::report_error("download-manager", "load task state", &error);
                return false;
            }
        };
        let mut paused = false;
        for task in rows.iter().filter(|task| matches!(task.status, 0 | 1 | 5)) {
            if self.park_ownerless_row(&task.task_id).await {
                paused = true;
                // 批量暂停不发通知，但先前单个暂停欠下的那次要补上。
                if self.take_pause_notice(&task.task_id) {
                    self.emit_paused_webhook(&task.task_id).await;
                }
            }
        }
        paused
    }

    /// 批量暂停中的失败任务：落 paused（单次批量落库、不逐任务发事件，尾部快照覆盖），
    /// 让已排程的自动重试到点时被 `is_task_in_error` 拦下。返回是否有任务被暂停。
    async fn pause_failed_batch(&mut self, candidates: &[&str], scope: FailedPause) -> bool {
        let mut failed: Vec<String> = Vec::new();
        for &id in candidates {
            if scope == FailedPause::RetryPending && !self.retry.is_scheduled(id) {
                #[cfg(feature = "plugins")]
                if let Some(pending) = self.pending_failure_diagnostics.get_mut(id) {
                    pending.retry_revoked = true;
                }
                continue;
            }
            match self.db.load_task_by_id(id).await {
                Ok(Some(task)) if task.status == 4 && self.can_pause_failure(id).await => {
                    failed.push(task.task_id)
                }
                Ok(_) => {}
                Err(error) => {
                    crate::logger::report_error("download-manager", "load task state", &error);
                }
            }
        }
        if failed.is_empty() {
            return false;
        }
        if let Err(error) = self.db.update_tasks_status_batch(&failed, 2).await {
            crate::logger::report_error("download-manager", "persist task state", &error);
            return false;
        }
        for id in &failed {
            self.retry_unschedule(id);
            self.retry.take_failover(id);
        }
        true
    }

    /// 批量暂停取消 Boost 后恢复让位任务：跳过本批内的任务、已完成的任务和
    /// 所在队列已停止的任务（与 `resume_all_eligible` 的准入一致）。
    async fn restore_boost_paused_after_batch(
        &mut self,
        paused: Vec<String>,
        idset: &HashSet<&str>,
    ) {
        let candidates: Vec<String> = paused
            .into_iter()
            .filter(|id| !idset.contains(id.as_str()))
            .collect();
        if candidates.is_empty() {
            return;
        }
        let rows = match self.db.load_tasks_by_ids(&candidates).await {
            Ok(r) => r,
            Err(e) => {
                log_info!("[manager] batch_pause: boost restore load error: {}", e);
                return;
            }
        };
        let info: HashMap<&str, &TaskInfo> = rows.iter().map(|t| (t.task_id.as_str(), t)).collect();
        for id in &candidates {
            let Some(t) = info.get(id.as_str()) else {
                continue;
            };
            if !may_auto_resume(t) {
                continue;
            }
            let running = self
                .queue
                .settings
                .get(t.queue_id.as_str())
                .map(|q| q.is_running)
                .unwrap_or(true);
            if running {
                self.resume_task(id).await;
            }
        }
    }

    /// 取消所有在途任务并等待下载 task 与 BT/DHT 持久化退出。
    pub async fn shutdown(&mut self) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
        let wait = self.begin_shutdown(deadline).await;
        self.receipts.collect_while(wait).await;
        let deadline = tokio::time::Instant::now() + SESSION_STOP_BUDGET;
        if !self.finish_shutdown(deadline).await {
            crate::logger::log_warn!("[manager] BT session did not stop in time");
        }
    }

    /// 停机期间先写下状态 3，收尾与通知随后由 [`Self::settle_after_shutdown`] 完成。
    /// 写不成时由它按常规路径再写。
    pub(crate) fn record_completion<'a>(
        &'a self,
        done: &'a TaskDone,
        deadline: tokio::time::Instant,
    ) -> impl Future<Output = ()> + Send + use<'a> {
        let (task_id, generation) = (done.task_id.as_str(), done.generation);
        let current = self.runs.is_live(task_id, generation)
            || self
                .runs
                .stopping(task_id)
                .is_some_and(|run| run.generation == generation);
        let write = match &done.phase {
            TaskDonePhase::Finished(outcome @ WorkerOutcome::Completed(_)) if current => {
                Some(outcome.persist(&self.db, task_id))
            }
            _ => None,
        };
        async move {
            let Some(write) = write else {
                return;
            };
            match tokio::time::timeout_at(deadline, write).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => crate::logger::report_error(
                    "download-manager",
                    "record completion during shutdown",
                    &error,
                ),
                Err(_) => {
                    crate::logger::log_warn!(
                        "[manager] recording a completion during shutdown timed out"
                    );
                }
            }
        }
    }

    /// 停机期间收到的结束回执：已写入「已完成」的任务照常走完成流程，其余保持库内状态，
    /// 下次启动续传。
    pub(crate) async fn settle_after_shutdown(&mut self, done: TaskDone) {
        let TaskDone {
            task_id,
            generation,
            phase: TaskDonePhase::Finished(outcome),
        } = done
        else {
            return;
        };
        if matches!(
            outcome,
            WorkerOutcome::Completed(_) | WorkerOutcome::Committed(_)
        ) {
            self.on_task_done(TaskDone::finished(task_id, generation, outcome))
                .await;
            return;
        }
        let active = self
            .runs
            .active(&task_id)
            .is_some_and(|run| run.generation == generation);
        let unsaved_recording = matches!(outcome, WorkerOutcome::Failed(_))
            && self
                .runs
                .stopping(&task_id)
                .is_some_and(|run| run.generation == generation && run.reports_failure());
        if !(active || unsaved_recording) {
            return;
        }
        if let Err(error) = outcome.persist(&self.db, &task_id).await {
            crate::logger::report_error(
                "download-manager",
                "persist failure during shutdown",
                &error,
            );
        } else if unsaved_recording {
            self.announce_failure(&task_id).await;
        }
    }

    /// 停机第一步：取消全部运行。返回的 future 等到 worker 全部退出或 `deadline`；其间调用方
    /// 须持续接收结束回执。
    pub(crate) async fn begin_shutdown(
        &mut self,
        deadline: tokio::time::Instant,
    ) -> impl Future<Output = ()> + use<> {
        #[cfg(feature = "bt")]
        self.integrity_checks.cancel_all();
        #[cfg(feature = "bt")]
        self.stage_gate.close();
        // 放开写入租约后，接替的进程会按日志续搬同一批文件。
        #[cfg(feature = "bt")]
        self.bt_moves.cancel_all();
        self.edit_jobs.cancel_all();
        self.file_hash_jobs.cancel_all();
        self.relocation_jobs.cancel_all();
        #[cfg(all(feature = "bt", feature = "plugins"))]
        self.archive_cancel.cancel();
        let prepare = async {
            self.requeue_resuming().await;
            // 做种时长平时只在状态迁移/顺带写/30 分钟兜底时落库，正常关机在此结算。
            #[cfg(feature = "bt")]
            self.flush_seed_times().await;
            // The actor stops consuming plugin retry events when shutdown begins.
            // Diagnose unresolved failures without waiting for, or classifying
            // as terminal, a retry decision the actor has not processed.
            #[cfg(feature = "plugins")]
            for (task_id, pending) in std::mem::take(&mut self.pending_failure_diagnostics) {
                if !pending.warned
                    && let Some(task) = self.current_failure_for_diagnostic(&task_id).await
                {
                    log_pending_task_failure(&task, pending.generation, "shutdown");
                }
            }
        };
        if tokio::time::timeout(STOP_PREPARE_BUDGET, prepare)
            .await
            .is_err()
        {
            crate::logger::log_warn!("[manager] saving task state before shutdown timed out");
        }
        #[cfg_attr(not(feature = "bt"), allow(unused_mut))]
        let mut handles = self.runs.shutdown();
        // 必须在取消任务令牌之后：点播靠它区分「暂停，下次重做合并」与「放弃合并，直接完成」。
        self.db.closing.cancel();
        #[cfg(feature = "bt")]
        handles.extend(self.take_bt_rebuild_job());
        // 排队任务只是这次没轮到：停机期间收尾的成品不能让队列显得已经下完。
        self.queue.occupancy_held = true;
        self.queue.pending.clear();
        async move {
            // 整体等待设上限：个别 spawn 卡住时不能拖死关停流程，使 actor 被整体 abort
            // 而来不及落盘活动日志。
            for mut handle in handles {
                if wait_for_download_exit(&mut handle, deadline, "wait for download shutdown").await
                {
                    handle.abort();
                    tracing::debug!("download shutdown deadline reached; worker aborted");
                }
            }
        }
    }

    /// 挂着恢复请求的停止中任务（重建会话 / 连接）库里是暂停，等待自动重试的库里是失败，
    /// 请求和排程都只在内存里：写回等待，下次启动才会继续。
    async fn requeue_resuming(&self) {
        let mut ids = self.pending_resume_task_ids();
        ids.extend(self.retry_pending_task_ids());
        let now = crate::auth::now_unix();
        let result = async {
            let paused: Vec<String> = self
                .db
                .load_tasks_by_ids(&ids)
                .await?
                .into_iter()
                // 刚改成定时开始的仍按计划时间启动。
                .filter(|task| match task.status {
                    2 => task.properties.scheduled_at <= now,
                    4 => {
                        self.retry.is_scheduled(&task.task_id)
                            || matches!(self.edit_resumes.get(&task.task_id), Some(Some(_)))
                    }
                    _ => false,
                })
                .map(|task| task.task_id)
                .collect();
            self.db.update_tasks_status_batch(&paused, 0).await
        };
        if let Err(error) = result.await {
            crate::logger::report_error("download-manager", "requeue resuming tasks", &error);
        }
    }

    /// 停机最后一步：清空运行登记，关停 BT 会话，并关闭进度通道让汇报任务排空后退出。
    /// 返回会话是否在 `deadline` 前关停。
    pub(crate) async fn finish_shutdown(&mut self, deadline: tokio::time::Instant) -> bool {
        self.runs.clear();
        self.file_hash_jobs.cancel_all();
        self.relocation_jobs.cancel_all();
        self.progress_tx = mpsc::channel(1).0.into();
        #[cfg(feature = "bt")]
        {
            // 会话超时也要给防吸血的最终落库留出时间。
            const GUARD_STOP_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);
            let mut stopped = true;
            if let Some(bt) = self.bt_session.take() {
                let worker = tokio::task::spawn_blocking(move || match Arc::try_unwrap(bt) {
                    Ok(owned) => owned.shutdown(),
                    Err(shared) => shared.shutdown(),
                });
                match tokio::time::timeout_at(deadline - GUARD_STOP_BUDGET, worker).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) if error.is_cancelled() => {
                        tracing::debug!("BT shutdown worker cancelled");
                    }
                    Ok(Err(error)) => crate::logger::report_error(
                        "download-manager",
                        "join BT shutdown worker",
                        &error,
                    ),
                    Err(_) => stopped = false,
                }
            }
            // BT 会话已关停（含其 Disconnected 回调）：停泵并做防吸血最终落库。
            stopped
                & tokio::time::timeout_at(deadline, self.bt_guard.shutdown())
                    .await
                    .is_ok()
        }
        #[cfg(not(feature = "bt"))]
        {
            let _ = deadline;
            true
        }
    }

    /// 全局恢复：恢复所有「运行中队列」内的 paused 任务；停止队列内的任务
    /// 不动（由「启动队列」显式恢复）。对齐 qBittorrent Start all，另外恢复
    /// 用户手动停止做种的已完成 BT 任务（见 [`Self::resume_user_stopped_seeds`]）。
    /// 返回尝试恢复的任务数。
    pub async fn resume_all_eligible(&mut self) -> usize {
        let resumed = match self.db.eligible_resume_task_ids().await {
            Ok(mut ids) => {
                for task in self.paused_uncommitted_failures().await {
                    let running = self
                        .queue
                        .settings
                        .get(&task.queue_id)
                        .is_none_or(|queue| queue.is_running);
                    if running && !ids.contains(&task.task_id) {
                        ids.push(task.task_id);
                    }
                }
                let n = ids.len();
                self.batch_resume(&ids).await;
                n
            }
            Err(e) => {
                log_info!("[manager] resume_all_eligible error: {}", e);
                0
            }
        };
        #[cfg(feature = "bt")]
        let resumed = resumed + self.resume_user_stopped_seeds().await;
        resumed
    }
}
