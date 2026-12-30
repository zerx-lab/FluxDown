//! 队列：增删改、定时启停与排队推进。

use super::DownloadManager;
use super::QueuedTask;
use super::is_magnet;
use super::meta_probe::META_PROBE_WINDOW;
use super::meta_probe::defer_meta_probe;
use super::parse_hhmm;
use crate::events::EngineEvent;
use crate::logger::log_info;
use crate::model::MAIN_QUEUE_ID;
use crate::model::QueueInfo;
use crate::model::TaskInfo;
use crate::model::is_always_running_queue;
use crate::model::is_builtin_queue;
use crate::protocol_proxy::DownloadProtocol;
use crate::queue_order::QueueOrderDelta;
use std::collections::HashMap;
use std::collections::HashSet;
use uuid::Uuid;

/// 定时边沿标识：`(queue_id, 是否启动边沿)`。启动/停止各是独立边沿，
/// 分别按天记账（见 `DownloadManager::schedule_fired`）。
pub(super) type ScheduleEdge = (String, bool);

/// 定时调度的边沿判定核心（纯函数）。
///
/// 对每个启用定时且 `day_bit` 命中的队列，找出「今天时刻已过（`now_min`）
/// 且 `fired` 账本里今天尚未处理」的启动/停止边沿：
/// - 返回值 `.0` = 本次新越过的全部边沿及其应记账的日期（通常是 `today`；
///   跨午夜窗口在凌晨补触发的「昨日启动边沿」记为昨天，不能占掉今天 23:00
///   的正常启动），保证每边沿每天至多处理一次——含手动启停后的不重复触发；
/// - 返回值 `.1` = 应执行的动作 `(queue_id, 是否启动)`；同队列同天两个
///   边沿都已越过时只看时间靠后的那个，平局（start == stop）取停止。它今天
///   已处理过就什么也不做：只改了较早的时刻，不能盖过较晚的那个。
pub(super) fn due_schedule_actions<'a>(
    queues: impl Iterator<Item = &'a QueueInfo>,
    fired: &HashMap<ScheduleEdge, chrono::NaiveDate>,
    today: chrono::NaiveDate,
    day_bit: i32,
    now_min: u32,
) -> (Vec<(ScheduleEdge, chrono::NaiveDate)>, Vec<ScheduleEdge>) {
    let mut passed_edges: Vec<(ScheduleEdge, chrono::NaiveDate)> = Vec::new();
    let mut actions: Vec<ScheduleEdge> = Vec::new();
    for q in queues {
        if !q.schedule_enabled || (q.schedule_days & day_bit) == 0 {
            continue;
        }
        // (边沿时刻, 是否启动边沿, 今天是否已处理)；未配置/非法的边沿跳过。
        let mut newest: Option<(u32, bool, bool)> = None;
        for (time, is_start) in [
            (parse_hhmm(&q.schedule_start), true),
            (parse_hhmm(&q.schedule_stop), false),
        ] {
            let Some(minute) = time else { continue };
            if now_min < minute {
                continue; // 今天尚未到点
            }
            let edge = (q.queue_id.clone(), is_start);
            let handled = fired.get(&edge) == Some(&today);
            if !handled {
                passed_edges.push((edge, today));
            }
            // 平局取停止边沿：迭代顺序 start 在前，`>=` 让后者覆盖——宁停不启。
            if newest.is_none_or(|(m, _, _)| minute >= m) {
                newest = Some((minute, is_start, handled));
            }
        }
        if let Some((_, is_start, false)) = newest {
            actions.push((q.queue_id.clone(), is_start));
        }
        // 跨午夜窗口（stop < start，如 23:00-07:00）：凌晨（now < stop）时昨日的
        // 启动边沿已过，睡眠/重启错过时需补触发，否则整晚都不会下载。
        if newest.is_none()
            && let (Some(start), Some(stop)) =
                (parse_hhmm(&q.schedule_start), parse_hhmm(&q.schedule_stop))
            && stop < start
            && now_min < stop
        {
            let prev_bit = if day_bit == 1 { 1 << 6 } else { day_bit >> 1 };
            let yesterday = today.pred_opt().unwrap_or(today);
            let key = (q.queue_id.clone(), true);
            let handled = matches!(fired.get(&key), Some(d) if *d == yesterday || *d == today);
            if (q.schedule_days & prev_bit) != 0 && !handled {
                passed_edges.push((key, yesterday));
                actions.push((q.queue_id.clone(), true));
            }
        }
    }
    (passed_edges, actions)
}

/// 定时判定用的本地日期、星期位与当天分钟数。
pub(super) fn schedule_now() -> (chrono::NaiveDate, i32, u32) {
    use chrono::{Datelike, Timelike};
    let now = chrono::Local::now();
    (
        now.date_naive(),
        1 << now.weekday().num_days_from_monday(),
        now.hour() * 60 + now.minute(),
    )
}

impl DownloadManager {
    pub(super) fn queue_display_name(&self, queue_id: &str) -> String {
        self.queue
            .settings
            .get(queue_id)
            .map(|q| q.name.clone())
            .unwrap_or_else(|| queue_id.to_string())
    }

    /// 登记某队列已占用；若它此前空闲（且不是启动恢复）则发一条 `queue.started`。
    ///
    /// `queue.started` 与 `queue.drained` 构成一对边沿：同一次忙碌区间只发一次，
    /// 之后到清空为止的入队/恢复都不会再触发。
    pub(super) fn mark_queue_occupied(&mut self, queue_id: &str) {
        if self.queue.occupy(queue_id) {
            self.emit_queue_started(queue_id.to_string());
        }
    }

    /// 发 `queue.started`；启动恢复期间静默（重启接回的占用不算新开始）。
    fn emit_queue_started(&self, queue_id: String) {
        if self.restoring_on_start {
            return;
        }
        let name = self.queue_display_name(&queue_id);
        self.emit_task_event(crate::model::WebhookEvent::queue_started(queue_id, name));
    }

    /// 重算每个队列的占用情况：对**由空转为占用**的队列发一条 `queue.started`，
    /// 对**由占用转为空**的队列发一条 `queue.drained`。
    ///
    /// 必须在任务**进入**（`enqueue_persisted_task` / `resume_task_inner`）与
    /// **离开**（`on_task_done` / `pause_task` / `delete_task`）活跃·待启动集合
    /// 的每个汇合点调用：两侧配合构成边沿触发，同一次忙碌/空闲不会重复通知。
    /// 已排程自动重试的任务视为仍占用，否则退避间隙会误报一次清空；挂起恢复的暂停
    /// （内部重建连接的「暂停 → 恢复」，或 flush 窗口内又被恢复）同理，旧 writer 收尾即
    /// 重新起飞。
    pub(super) fn sync_queue_occupancy(&mut self) {
        if self.queue.occupancy_held {
            return;
        }
        let mut occupied: HashSet<String> = self
            .runs
            .active_runs()
            .map(|e| e.queue_id.clone())
            .collect();
        occupied.extend(self.queue.pending.queue_ids().cloned());
        occupied.extend(
            self.retry
                .scheduled()
                .map(|(_, queue_id)| queue_id.to_owned()),
        );
        occupied.extend(
            self.runs
                .iter_resuming()
                .map(|(_, run)| run.queue_id.clone()),
        );
        occupied.extend(self.edit_resumes.values().flatten().cloned());
        let (drained, started) = self.queue.set_occupied(occupied);
        for queue_id in drained {
            let name = self.queue_display_name(&queue_id);
            self.emit_task_event(crate::model::WebhookEvent::queue_drained(queue_id, name));
        }
        for queue_id in started {
            self.emit_queue_started(queue_id);
        }
    }

    /// 立即发布队列顺序；用户批量操作不等待合并节拍。只发相对上次已发布顺序的差异
    /// （队首出队只带被移除的任务），首次与用户调序时发全量。
    pub(super) fn broadcast_queue_positions(&mut self) {
        match self.queue.publish_order() {
            QueueOrderDelta::Unchanged => {}
            QueueOrderDelta::Full(positions) => self
                .sink
                .emit(EngineEvent::QueuePositionsChanged(positions)),
            QueueOrderDelta::Incremental { removed, added } => self
                .sink
                .emit(EngineEvent::QueueOrderChanged { removed, added }),
        }
    }

    /// 宿主每 250ms 调用；只有排队顺序可能变化时才做差异计算与发送。
    pub fn flush_queue_positions(&mut self) {
        if self.queue.is_reordered() {
            self.broadcast_queue_positions();
        }
    }

    /// Load all named queues from the database into the in-memory cache.
    /// Must be called once after the manager is created (before the event loop).
    pub async fn load_queues(&mut self) {
        match self.db.load_all_queues().await {
            Ok(qs) => {
                self.queue.settings.clear();
                for q in qs {
                    // Sync the limiter if one already exists.
                    self.limits.set_queue(&q.queue_id, q.speed_limit_kbps);
                    self.queue.settings.insert(q.queue_id.clone(), q);
                }
            }
            Err(e) => log_info!("[manager] load_queues error: {}", e),
        }
    }

    /// Whether the named queue `queue_id` has room for another task.
    /// Returns true when:
    ///   - The queue has no max_concurrent limit (0), OR
    ///   - The number of active tasks assigned to that queue is below the limit.
    pub(super) fn has_queue_capacity(&self, queue_id: &str) -> bool {
        // Default/empty queue_id: no queue-level limit.
        if queue_id.is_empty() {
            return true;
        }
        // `max_concurrent <= 0` = unlimited (avoid `-1 as usize` wrapping).
        let queue_max = self
            .queue
            .settings
            .get(queue_id)
            .map(|q| q.max_concurrent)
            .unwrap_or(0);
        if queue_max <= 0 {
            return true;
        }
        // BT tasks bypass the queue entirely: they neither obey nor consume
        // queue slots (same as `has_capacity`).
        self.runs.occupancy(Some(queue_id)) < queue_max as usize
    }

    /// 启动已摘出队列的任务。正在改目录或上次没收拾完时文件不能动：落回暂停，改完由挂起的恢复
    /// 接着下载。
    pub(super) async fn start_queued(&mut self, queued: QueuedTask) {
        if self.defer_resume_to_edit(&queued.task_id).await
            || self.hold_resume_for_relocation(&queued.task_id).await
        {
            if let Err(error) = self.db.update_task_status(&queued.task_id, 2, "").await {
                crate::logger::report_error("download-manager", "persist task state", &error);
                return;
            }
            self.emit_progress_from_db(&queued.task_id, 2, 0, "", 0)
                .await;
            return;
        }
        if queued.is_resume {
            self.do_resume_task(&queued.task_id).await;
        } else {
            self.do_start_task(queued).await;
        }
    }

    /// Try to start tasks from the pending queue until we run out of capacity.
    ///
    /// Queue-aware: tasks blocked only by their queue's concurrent limit are
    /// skipped so that tasks from other queues (or the default queue) can
    /// proceed, rather than blocking the entire pending queue.
    pub(super) async fn drain_queue(&mut self) {
        // BT 被禁用：排队中的 BT 项不得启动（启动即会因会话拒绝而落成失败），
        // 先整体摘出并落回暂停，与 auto_resume_on_start 的「跳过」语义一致。
        self.park_pending_bt_tasks().await;
        if self.queue.pending.is_empty() || !self.has_capacity() {
            return;
        }
        // 满额早退（O(队列数)）：所有仍有排队项的队列都已达并发上限时，没有任何
        // 排队项可启动，不必逐项扫描——队列级限额饱和时每个完成任务都会走到这里。
        if !self
            .queue
            .pending
            .queue_ids()
            .any(|queue_id| self.has_queue_capacity(queue_id))
        {
            return;
        }
        let initial_len = self.queue.pending.len();
        // 按序扫描：只摘出实际能启动的项，因队列级限额被跳过的项原位保留
        // （`cursor` 之前全是被跳过的项），保持 FIFO 与队列顺序，不搬运整条队列。
        // 已确认满额的队列记入 `blocked`，其余排队项一旦全属满额队列即停止扫描。
        let mut blocked: HashSet<String> = HashSet::new();
        let mut blocked_items = 0usize;
        let mut cursor = 0usize;
        while self.has_capacity() {
            if self.queue.pending.len().saturating_sub(blocked_items) == 0 {
                break;
            }
            let Some(item) = self.queue.pending.get(cursor) else {
                break;
            };
            // Edge case: task was resumed/cancelled while queued — drop it.
            if self.runs.is_active(&item.task_id) {
                if blocked.contains(item.queue_id.as_str()) {
                    blocked_items = blocked_items.saturating_sub(1);
                }
                self.queue.pending.remove(cursor);
                continue;
            }
            if blocked.contains(item.queue_id.as_str()) {
                cursor += 1;
                continue;
            }
            // 正在改目录：文件不能动。原位等待，仍算未完成的工作；编辑收尾会再走一遍这里。
            if self.edit_jobs.is_running(&item.task_id) {
                cursor += 1;
                continue;
            }
            // 会话重建中：BT 项原位等待，由重建收尾统一启动。
            #[cfg(feature = "bt")]
            if self.bt_rebuild.is_some() && item.is_bt() {
                cursor += 1;
                continue;
            }
            // Queue-level concurrency check: keep (don't start) if the
            // target queue is full; it may be drained on a future call.
            if !self.has_queue_capacity(&item.queue_id) {
                let queue_id = item.queue_id.clone();
                blocked_items += self.queue.pending.queued_in(&queue_id);
                blocked.insert(queue_id);
                cursor += 1;
                continue;
            }
            let Some(queued) = self.queue.pending.remove(cursor) else {
                break;
            };
            self.start_queued(queued).await;
        }

        if self.queue.pending.len() != initial_len {
            if self.queue.pending.is_empty() {
                self.broadcast_queue_positions();
            } else {
                self.queue.mark_reordered();
            }
        }
    }

    /// 排队分发：有容量（或 BT 恒直启）立即启动，否则入 `pending_queue` 并广播
    /// 位置。`create_task` 尾部与清单裂变（`apply_manifest_fission`）的兄弟任务
    /// 分发共用，避免复制粘贴（B5 契约）。`has_resolver` 为 true 时跳过
    /// meta-probe（探测原始页面 URL 无意义，二段解析会取得真实直链）。
    pub(super) async fn enqueue_persisted_task(&mut self, queued: QueuedTask, has_resolver: bool) {
        // 与 create_task 建任务时的判定式一致（is_torrent_file_url 未涵盖——
        // 该分支历来只按 magnet/内嵌种子字节判定，保持原行为不变）。
        let is_bt = is_magnet(&queued.url) || !queued.torrent_file_bytes.is_empty();
        if is_bt || (self.has_capacity() && self.has_queue_capacity(&queued.queue_id)) {
            self.do_start_task(queued).await;
            // If do_start_task failed early (e.g. BT session init), the slot
            // was freed — drain the queue so pending tasks can proceed.
            self.drain_queue().await;
            self.sync_queue_occupancy();
        } else {
            log_info!(
                "[manager] queuing task {} (active={}, max={}, queue={})",
                queued.task_id,
                self.runs.active_len(),
                self.max_concurrent,
                queued.queue_id
            );
            // 保存探测所需信息（queued 即将被 move 进队列）
            let probe_tid = queued.task_id.clone();
            let probe_url = queued.url.clone();
            let probe_name = queued.file_name.clone();
            let protocol = DownloadProtocol::for_source(
                &queued.url,
                queued.audio_url.is_some(),
                queued.hls_hint,
            );
            let skip_probe = defer_meta_probe(protocol, queued.hint_file_size);
            // 只探测队首窗口内的任务：批量导入的长队列不为每个任务发探测，
            // 轮到下载时自然得到名字与大小。
            let in_probe_window = self.queue.pending.len() < META_PROBE_WINDOW;
            let probe_context = if !has_resolver && !skip_probe && in_probe_window {
                let mut spec = crate::request_spec::RequestSpec::from_captured(
                    queued.method.as_deref(),
                    queued.cookies.clone(),
                    queued.referrer.clone(),
                    queued.extra_headers.clone(),
                    queued.body.clone(),
                );
                self.proxy_config.warm_system_proxy(&queued.proxy_url).await;
                let egress = self.task_http_context(
                    (&queued.url, protocol, None),
                    &queued.proxy_url,
                    &queued.user_agent,
                    &queued.queue_id,
                    queued.ignore_tls_errors,
                    None,
                );
                match egress {
                    Ok(egress) => {
                        spec.egress = egress.router;
                        spec.site_request_headers = self.site_request_headers.clone();
                        spec.explicit_user_agent = !queued.user_agent.trim().is_empty();
                        spec.initial_captured_user_agent = queued.initial_captured_user_agent;
                        if spec.initial_captured_user_agent {
                            spec.initial_capture_fallback_ua =
                                Some(self.resolved_task_ua("", &queued.queue_id).to_owned());
                        }
                        if !spec.explicit_user_agent {
                            spec.site_user_agent_rules = self.site_user_agent_rules.clone();
                        }
                        Some((spec, egress.client, egress.proxy))
                    }
                    Err(error) => {
                        crate::logger::report_warning(
                            "download-manager",
                            "metadata probe egress",
                            &error,
                        );
                        None
                    }
                }
            } else {
                None
            };
            let probe_extras = if probe_context.is_some() {
                Some(
                    self.meta_probe_extras(
                        &queued.task_id,
                        &queued.url,
                        &queued.file_name,
                        &queued.save_dir,
                        &queued.proxy_url,
                        queued.ignore_tls_errors,
                        &queued.user_agent,
                        &queued.queue_id,
                    )
                    .await,
                )
            } else {
                None
            };
            // 新增只会使此队列变为占用，不必重扫全部待启动项。
            self.mark_queue_occupied(&queued.queue_id);
            self.queue.pending.push_back(queued);
            if !self.suppress_bulk_broadcasts {
                self.queue.mark_reordered();
            }
            // 与稍后下载共用探测策略。resolver 的原始页面不提供下载元数据。
            if !has_resolver && skip_probe {
                self.fill_provisional_name(&probe_tid, &probe_url, &probe_name, protocol)
                    .await;
            } else if let Some((probe_spec, probe_client, probe_proxy)) = probe_context
                && let Some((interceptor, task_ctx, run_meta)) = probe_extras
            {
                self.spawn_meta_probe(
                    probe_tid,
                    probe_url,
                    probe_name,
                    probe_spec,
                    probe_client,
                    probe_proxy,
                    interceptor,
                    task_ctx,
                    run_meta,
                );
            }
        }
    }

    /// 恢复请求进等待队列。
    pub(super) async fn queue_resume(&mut self, t: TaskInfo) {
        let url = t.url.clone();
        self.queue_resume_as(t, url).await;
    }

    /// 同 [`Self::queue_resume`]；`url` 是实际要下载的地址，决定排队项按哪种协议等待。
    pub(super) async fn queue_resume_as(&mut self, t: TaskInfo, url: String) {
        // 排队即 pending：持久化 status=0，让批量操作尾部的
        // TasksSnapshot（按 DB 生成）不会把排队任务回显成 paused。
        if let Err(error) = self.db.update_task_status(&t.task_id, 0, "").await {
            crate::logger::report_error("download-manager", "persist task state", &error);
            // 库里可能还是「准备中」，而它已没有 worker：稍后落成暂停。
            if !self.uncommitted.contains_key(&t.task_id) {
                self.defer_pause(&t.task_id, false);
            }
            return;
        }
        // 还没写成的旧结果作废，否则补写会盖掉排队态。
        self.uncommitted.remove(&t.task_id);
        #[cfg(feature = "plugins")]
        self.pending_failure_diagnostics.remove(&t.task_id);
        // Notify the host: task is now queued (pending), not actively resuming.
        // Without this signal, the UI keeps all tasks stuck in "resuming" status
        // even though only max_concurrent are actually downloading.
        self.sink.emit(EngineEvent::TaskProgress {
            task_id: t.task_id.clone(),
            status: 0, // pending/queued
            downloaded_bytes: t.downloaded_bytes,
            total_bytes: t.total_bytes,
            speed: 0,
            file_name: t.file_name.clone(),
            save_dir: t.save_dir.clone(),
            url: t.url.clone(),
            error_message: String::new(),
            upload_speed_bps: 0,
            uploaded_bytes: t.uploaded_bytes,
            seeding_status: t.seeding_status,
            seeding_message: t.seeding_message.clone(),
            seeding_time_secs: t.seeding_time_secs,
        });
        let mut queued = QueuedTask::for_resume(t);
        queued.url = url;
        self.queue.pending.push_back(queued);
        // 单任务恢复立即发布位置；连续创建走宿主节拍合并。
        self.broadcast_queue_positions();
    }

    // -----------------------------------------------------------------------
    // Named queue management
    // -----------------------------------------------------------------------

    /// Broadcast the current list of named queues to the host.
    pub async fn send_all_queues(&self) {
        match self.db.load_all_queues().await {
            Ok(queues) => self.sink.emit(EngineEvent::QueuesChanged(queues)),
            Err(e) => log_info!("[manager] load_all_queues error: {}", e),
        }
    }

    /// Create a new named queue and broadcast the updated list.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_queue(
        &mut self,
        name: String,
        speed_limit_kbps: i64,
        upload_limit_kbps: i64,
        max_concurrent: i32,
        default_save_dir: String,
        default_segments: i32,
        default_user_agent: String,
    ) {
        let id = Uuid::now_v7().to_string();
        let position = match self.db.queue_count().await {
            Ok(n) => n,
            Err(e) => {
                log_info!("[manager] queue_count error: {}", e);
                0
            }
        };
        if let Err(e) = self
            .db
            .insert_queue(
                &id,
                &name,
                speed_limit_kbps,
                upload_limit_kbps,
                max_concurrent,
                &default_save_dir,
                position,
                default_segments,
                &default_user_agent,
            )
            .await
        {
            log_info!("[manager] insert_queue error: {}", e);
            return;
        }
        // Sync in-memory cache.
        self.queue.settings.insert(
            id.clone(),
            QueueInfo {
                queue_id: id.clone(),
                name: name.clone(),
                speed_limit_kbps,
                upload_limit_kbps,
                max_concurrent,
                default_save_dir,
                position,
                default_segments,
                default_user_agent,
                is_running: true,
                schedule_enabled: false,
                schedule_start: String::new(),
                schedule_stop: String::new(),
                schedule_days: 127,
            },
        );
        log_info!("[manager] created queue: id={}, name={}", id, name);
        self.send_all_queues().await;
    }

    /// Update an existing queue and broadcast the updated list.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_queue(
        &mut self,
        queue_id: String,
        name: String,
        speed_limit_kbps: i64,
        upload_limit_kbps: i64,
        max_concurrent: i32,
        default_save_dir: String,
        default_segments: i32,
        default_user_agent: String,
    ) {
        // 内置队列不可重命名（UI 按固定 ID 显示本地化名称）；其余设置照常。
        let name = if is_builtin_queue(&queue_id) {
            self.queue
                .settings
                .get(&queue_id)
                .map(|q| q.name.clone())
                .unwrap_or(name)
        } else {
            name
        };
        if let Err(e) = self
            .db
            .update_queue(
                &queue_id,
                &name,
                speed_limit_kbps,
                upload_limit_kbps,
                max_concurrent,
                &default_save_dir,
                default_segments,
                &default_user_agent,
            )
            .await
        {
            log_info!("[manager] update_queue error: {}", e);
            return;
        }
        // Sync in-memory cache.
        if let Some(q) = self.queue.settings.get_mut(&queue_id) {
            if q.speed_limit_kbps.max(0) != speed_limit_kbps.max(0) {
                self.db
                    .speed_history_live()
                    .limiter_policy_changed(|id, bound| {
                        bound.or_else(|| self.runs.active(id).map(|run| run.queue_id.as_str()))
                            == Some(queue_id.as_str())
                    });
            }
            q.name = name;
            q.speed_limit_kbps = speed_limit_kbps;
            q.upload_limit_kbps = upload_limit_kbps;
            q.max_concurrent = max_concurrent;
            q.default_save_dir = default_save_dir;
            q.default_segments = default_segments;
            q.default_user_agent = default_user_agent;
        }
        // If a per-queue limiter already exists, update its limit in place.
        self.limits.set_queue(&queue_id, speed_limit_kbps);
        log_info!("[manager] updated queue: {}", queue_id);
        self.send_all_queues().await;
        // 并发上限可能被调大：让被旧上限卡住的排队任务立即起跑。
        self.drain_queue().await;
    }

    /// Move a task to a different queue and broadcast the updated queue list.
    ///
    /// # Errors
    ///
    /// `edit-busy`：任务正在保存属性或改目录；`db: …`：写库失败。
    pub async fn move_task_to_queue(
        &mut self,
        task_id: String,
        queue_id: String,
    ) -> Result<(), String> {
        if self.edit_jobs.is_running(&task_id) {
            return Err("edit-busy".to_owned());
        }
        // '' 已不是有效归属：兜底重映射到主队列（兼容旧客户端信号）。
        let queue_id = if queue_id.is_empty() {
            MAIN_QUEUE_ID.to_string()
        } else {
            queue_id
        };
        self.db
            .move_task_to_queue(&task_id, &queue_id)
            .await
            .map_err(|error| format!("db: {error:#}"))?;
        self.db.speed_history_live().route_changed(&task_id).await;
        // If the task is currently active, update its tracked queue.
        // Note: the existing speed limiter runs to completion; the new
        // queue limiter takes effect on next resume.
        // flush 窗口内挂起恢复的任务同样按新队列占槽。
        self.runs.set_queue(&task_id, &queue_id);
        // 若任务仍在 pending_queue 等待中,同步更新其 queue_id;否则 drain_queue 会用
        // 陈旧 queue_id 做 has_queue_capacity 门控,do_start_task 又据其选定限速器与
        // 写入 active 条目,导致任务实际跑在旧队列下、并发/限速归错队列且与 DB/UI 不一致。
        // task_id 在 pending_queue 中唯一(入队前有去重守卫),命中即可 break。
        self.queue.pending.set_task_queue(&task_id, &queue_id);
        // 停止队列按登记的归属收集等待重试与等待改完恢复的任务。
        self.retry.set_queue(&task_id, &queue_id);
        if let Some(Some(resuming)) = self.edit_resumes.get_mut(&task_id) {
            resuming.clone_from(&queue_id);
        }
        log_info!("[manager] moved task {} to queue '{}'", task_id, queue_id);
        // 定向广播归属变化：AllQueues 只带队列元数据，不带任务归属，
        // 客户端任务表若不更新会导致「移动到队列」看似无效。
        self.sink.emit(EngineEvent::TaskQueueChanged {
            task_id: task_id.clone(),
            queue_id,
        });
        // 归属事件不带新次序，补发完整任务，客户端才会把它排在目标队列末尾。正在下载的
        // 不补：库里的进度比实时的旧，进度条会倒跳，而次序只对等待中的任务有意义。
        // 等自动重试的也不补：完整任务里的「失败」是最终结果，重试期间不能发。
        if !self.runs.is_active(&task_id) && !self.retry.is_scheduled(&task_id) {
            let _order = self.db.lock_event_order().await;
            match self.db.load_task_by_id(&task_id).await {
                Ok(Some(task)) => self.sink.emit(EngineEvent::TaskChanged(Box::new(task))),
                Ok(None) => {}
                Err(error) => {
                    crate::logger::report_error("download-manager", "load moved task", &error);
                }
            }
        }
        self.send_all_queues().await;
        // 目标队列若有空位，排队中的任务（含刚移入的）应立即起跑。
        self.drain_queue().await;
        self.sync_queue_occupancy();
        Ok(())
    }

    /// 启动队列：置运行态并按队列内顺序（`queue_order` → `created_at`）
    /// 恢复其中所有 pending/paused 任务，经全局/队列并发门控依次开跑或
    /// 排队等待。幂等：已在运行时仅补启动未跑的任务。
    pub async fn start_queue(&mut self, queue_id: String) {
        if !self.queue.settings.contains_key(&queue_id) {
            log_info!("[manager] start_queue: unknown queue '{}'", queue_id);
            return;
        }
        if let Err(e) = self.db.set_queue_running(&queue_id, true).await {
            log_info!("[manager] start_queue: persist error: {}", e);
            return;
        }
        if let Some(q) = self.queue.settings.get_mut(&queue_id) {
            q.is_running = true;
        }
        let mut ids = match self.db.queue_startable_task_ids(&queue_id).await {
            Ok(ids) => ids,
            Err(e) => {
                log_info!("[manager] start_queue: load tasks error: {}", e);
                Vec::new()
            }
        };
        for task in self.paused_uncommitted_failures().await {
            if task.queue_id == queue_id && !ids.contains(&task.task_id) {
                ids.push(task.task_id);
            }
        }
        log_info!(
            "[manager] start_queue '{}': resuming {} task(s)",
            queue_id,
            ids.len()
        );
        self.batch_resume(&ids).await;
        self.send_all_queues().await;
    }

    /// 停止队列：置停止态并暂停其中所有排队中与活跃的任务。任务保持
    /// paused，等待下次「启动队列」按序恢复；其他队列不受影响（释放的
    /// 并发槽位立即让给它们）。恒运行队列（主队列）拒绝停止。
    pub async fn stop_queue(&mut self, queue_id: String) {
        if !self.queue.settings.contains_key(&queue_id) {
            log_info!("[manager] stop_queue: unknown queue '{}'", queue_id);
            return;
        }
        if is_always_running_queue(&queue_id) {
            log_info!("[manager] stop_queue: '{}' always runs; ignored", queue_id);
            return;
        }
        if let Err(e) = self.db.set_queue_running(&queue_id, false).await {
            log_info!("[manager] stop_queue: persist error: {}", e);
            return;
        }
        if let Some(q) = self.queue.settings.get_mut(&queue_id) {
            q.is_running = false;
        }
        // 先摘排队中的、再暂停活跃的——顺序由 batch_pause 内部保证（反了会
        // 让 pause 触发的 drain_queue 把本队列仍在排队的任务顶进刚释放的槽位）。
        let mut to_pause: Vec<String> = self
            .queue
            .pending
            .iter()
            .filter(|entry| entry.queue_id == queue_id)
            .map(|entry| entry.task_id.clone())
            .collect();
        to_pause.extend(
            self.runs
                .iter_active()
                .filter(|(_, entry)| entry.queue_id == queue_id)
                .map(|(id, _)| id.clone()),
        );
        // 等待自动重试的失败任务：不暂停的话重试到点会在已停止的队列里重新跑起来。
        to_pause.extend(
            self.retry
                .scheduled()
                .filter(|(_, retry_queue)| *retry_queue == queue_id)
                .map(|(id, _)| id.to_owned()),
        );
        // 重建连接 flush 窗口内的任务（已转入停止中）：不暂停的话旧 writer 收尾后
        // 会在已停止的队列里自动恢复。
        to_pause.extend(
            self.runs
                .iter_resuming()
                .filter(|(_, run)| run.queue_id == queue_id)
                .map(|(id, _)| id.clone()),
        );
        // 插件的失败回调还没结束：它之后请求的重试同样要作废。
        #[cfg(feature = "plugins")]
        {
            let reporting: Vec<String> = self.pending_failure_diagnostics.keys().cloned().collect();
            match self.db.load_tasks_by_ids(&reporting).await {
                Ok(tasks) => to_pause.extend(
                    tasks
                        .into_iter()
                        .filter(|task| task.queue_id == queue_id)
                        .map(|task| task.task_id),
                ),
                Err(error) => {
                    crate::logger::report_error("download-manager", "load failed tasks", &error);
                }
            }
        }
        to_pause.extend(self.unregistered_in_queue(&queue_id).await);
        // 让位给 Boost 的任务本就是暂停态：撤下登记，Boost 结束才不会在已停止的队列里恢复它。
        match self.db.load_tasks_by_ids(&self.auto_paused_ids).await {
            Ok(tasks) => {
                let yielded = tasks
                    .iter()
                    .filter(|task| task.queue_id == queue_id)
                    .map(|task| task.task_id.as_str())
                    .collect();
                self.forget_auto_paused(&yielded).await;
            }
            Err(error) => {
                crate::logger::report_error("download-manager", "load yielded tasks", &error);
            }
        }
        log_info!(
            "[manager] stop_queue '{}': pausing {} task(s)",
            queue_id,
            to_pause.len()
        );
        self.batch_pause(&to_pause).await;
        self.send_all_queues().await;
    }

    /// 更新队列的每日定时计划并广播。`start`/`stop` 为 `HH:MM`（空 = 该
    /// 边沿不定时，两者彼此独立：只停不启/只启不停均合法）；`days` 为
    /// 星期位掩码（bit0=周一 … bit6=周日），0 视作每天。非法时间格式
    /// 忽略本次更新；恒运行队列（主队列）不可定时，同样忽略。
    pub async fn set_queue_schedule(
        &mut self,
        queue_id: String,
        enabled: bool,
        start: String,
        stop: String,
        days: i32,
    ) {
        if is_always_running_queue(&queue_id) {
            log_info!(
                "[manager] set_queue_schedule: '{}' always runs and cannot be scheduled",
                queue_id
            );
            return;
        }
        if (!start.is_empty() && parse_hhmm(&start).is_none())
            || (!stop.is_empty() && parse_hhmm(&stop).is_none())
        {
            log_info!(
                "[manager] set_queue_schedule: invalid time '{}'/'{}' for '{}'",
                start,
                stop,
                queue_id
            );
            return;
        }
        // 已到点的先按旧计划处理完，否则下面会把它们当成新计划里不该补触发的时刻。
        self.tick_queue_schedules().await;
        let days = if days & 0x7f == 0 { 0x7f } else { days & 0x7f };
        // 两个时刻都为空的「启用」没有任何可执行的动作——规范化为未启用，
        // 杜绝「已启用但永不触发」的僵尸状态（侧栏定时图标等 UI 均以
        // schedule_enabled 判定，必须真实）。
        let enabled = enabled && !(start.is_empty() && stop.is_empty());
        if let Err(e) = self
            .db
            .set_queue_schedule(&queue_id, enabled, &start, &stop, days)
            .await
        {
            log_info!("[manager] set_queue_schedule error: {}", e);
            return;
        }
        if let Some(q) = self.queue.settings.get_mut(&queue_id) {
            let same_start = q.schedule_start == start;
            let same_stop = q.schedule_stop == stop;
            let only_days = q.schedule_enabled && enabled && same_start && same_stop;
            q.schedule_enabled = enabled;
            q.schedule_start = start;
            q.schedule_stop = stop;
            q.schedule_days = days;
            // 改过的时刻当天仍可触发；没改的不重放，否则下午改一下启动时刻，早上的停止
            // 会再执行一次，把用户手动启动的队列停掉。
            self.schedule_fired.retain(|(id, is_start), _| {
                *id != queue_id || if *is_start { same_start } else { same_stop }
            });
            // 只改了星期：勾上今天不补触发今天已经过去的时刻。
            if only_days {
                let (today, day_bit, now_min) = schedule_now();
                let (passed, _) = due_schedule_actions(
                    std::iter::once(&*q),
                    &self.schedule_fired,
                    today,
                    day_bit,
                    now_min,
                );
                self.schedule_fired.extend(passed);
            }
        }
        log_info!("[manager] updated schedule for queue '{}'", queue_id);
        self.send_all_queues().await;
    }

    /// 持久化队列内任务顺序（写为 1..N 的 `queue_order`），「启动队列」
    /// 按此顺序恢复。调用方传入该队列任务的完整新顺序。
    pub async fn reorder_queue_tasks(&mut self, queue_id: String, ordered_ids: Vec<String>) {
        if ordered_ids.is_empty() {
            return;
        }
        if let Err(e) = self.db.reorder_queue_tasks(&queue_id, &ordered_ids).await {
            log_info!("[manager] reorder_queue_tasks error: {}", e);
        }
    }

    /// 队列定时调度 tick（宿主每 20~30s 调用一次）。
    ///
    /// 边沿触发 + 当日补触发：对每个启用定时且当天生效的队列，找出「今天
    /// 时刻已过且尚未处理」的启动/停止边沿——同一分钟内多次 tick、手动
    /// 启停后同一天不会重复触发；休眠/重启错过的边沿在当天恢复运行后补
    /// 触发一次。同天两个边沿都新近越过时只执行时间靠后的那个。
    pub async fn tick_queue_schedules(&mut self) {
        let (today, day_bit, now_min) = schedule_now();
        let (passed_edges, actions) = due_schedule_actions(
            self.queue.settings.values(),
            &self.schedule_fired,
            today,
            day_bit,
            now_min,
        );
        for (key, date) in passed_edges {
            self.schedule_fired.insert(key, date);
        }
        for (queue_id, is_start) in actions {
            log_info!(
                "[manager] queue schedule fired: '{}' → {}",
                queue_id,
                if is_start { "start" } else { "stop" }
            );
            if is_start {
                self.start_queue(queue_id).await;
            } else {
                self.stop_queue(queue_id).await;
            }
        }
    }
}
