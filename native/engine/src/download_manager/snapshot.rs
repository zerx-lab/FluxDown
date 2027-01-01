//! 任务列表、分段与统计的读取与推送。

use super::DownloadManager;
use super::ReservedTempPath;
use super::create::file_name_claimed_by_others;
use super::create::file_owned_by_others;
use super::create::webhook_provisional_file_name;
use super::download_temp_path;
#[cfg(feature = "bt")]
use super::is_bt_url;
use super::rename;
#[cfg(feature = "bt")]
use super::startup_cleanup;
#[cfg(feature = "bt")]
use crate::bt_downloader;
use crate::db::Db;
use crate::downloader;
use crate::events::EngineEvent;
use crate::logger::log_info;
use crate::model::SegmentDetail;
use crate::model::TaskInfo;
use crate::path_guard::is_safe_file_name;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// 搬移没收拾成时，多久后第一次重试。
pub(super) const RELOCATION_RETRY_WAIT: Duration = Duration::from_secs(5);

/// 改名等发布锁的上限；目标盘没有响应时不能一直占着 actor。
pub(super) const RENAME_LOCK_TIMEOUT: Duration = Duration::from_secs(1);
/// 启动装载读写库失败后的重试间隔。
const STARTUP_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

impl DownloadManager {
    // -----------------------------------------------------------------------
    // Webhook 任务事件推送（免费自托管）
    // -----------------------------------------------------------------------

    /// 共享的 webhook 分发器句柄（宿主经 [`crate::Engine`] 的门面方法读取
    /// 投递日志 / 发测试）。
    pub fn webhook(&self) -> Arc<crate::webhook::WebhookDispatcher> {
        self.webhook.clone()
    }

    /// 从 config 表装载端点列表（`Engine::new` 调用一次）。
    pub async fn load_webhook_endpoints(&self) {
        let json = match self
            .db
            .get_config(crate::webhook::CONFIG_KEY_ENDPOINTS)
            .await
        {
            Ok(value) => value.unwrap_or_default(),
            Err(error) => {
                crate::logger::report_warning("download-manager", "load webhook endpoints", &error);
                return;
            }
        };
        self.webhook.reload_endpoints(&json);
    }

    /// 端点表热重载（宿主 `SaveConfig`/`ApplyConfig` 命中
    /// `webhook.endpoints` 时调用；解析失败保留旧表）。
    pub fn set_webhook_endpoints(&self, json: &str) {
        self.webhook.reload_endpoints(json);
    }

    /// 组装一条任务事件的 webhook 载荷。队列名取内存镜像，无需查库。
    ///
    /// `task.created` / `task.started` 早于探测，未指定文件名的任务此时 `file_name`
    /// 还是空的；按来源 URL 补一个临时名，否则预设模板的摘要行只剩空白。
    pub(super) fn webhook_task_event(
        &self,
        kind: crate::model::WebhookEventKind,
        mut task: crate::model::WebhookTask,
        queue_id: &str,
    ) -> crate::model::WebhookEvent {
        if task.file_name.trim().is_empty() {
            task.file_name = webhook_provisional_file_name(&task.url);
        }
        crate::model::WebhookEvent::task(
            kind,
            task,
            queue_id.to_string(),
            self.queue_display_name(queue_id),
        )
    }

    /// 由 [`TaskInfo`] 直接构造事件（终态/暂停点位上任务行已在手）。
    /// `url` 取真实来源：`.torrent` 任务的 `url` 是 `torrent-file://local`
    /// 哨兵，推给用户毫无意义。
    pub(super) fn webhook_event_from_task(
        &self,
        kind: crate::model::WebhookEventKind,
        task: &TaskInfo,
    ) -> crate::model::WebhookEvent {
        self.webhook_task_event(
            kind,
            crate::model::WebhookTask {
                id: task.task_id.clone(),
                file_name: task.file_name.clone(),
                url: if task.origin_url.is_empty() {
                    task.url.clone()
                } else {
                    task.origin_url.clone()
                },
                save_dir: task.save_dir.clone(),
                total_bytes: task.total_bytes,
                status: task.status,
                error_message: task.error_message.clone(),
            },
            &task.queue_id,
        )
    }

    /// 所有语义事件触发点的唯一出口：照旧交给自托管 webhook，同时经 EventSink
    /// 发一条 [`EngineEvent::TaskNotice`] 供 agent 做云端推送（宿主不关心则忽略）。
    /// 返回值沿用 [`crate::webhook::WebhookDispatcher::emit`]（投出的端点数）。
    pub(super) fn emit_task_event(&self, event: crate::model::WebhookEvent) -> usize {
        let notice = crate::model::TaskNotice::from_event(&event);
        let delivered = self.webhook.emit(event);
        self.sink.emit(EngineEvent::TaskNotice(notice));
        delivered
    }

    /// 不自动重试的失败（插件解析失败、解析插件不可用、暂停时没保存成的录制、不能恢复的浏览器
    /// 任务）：状态 4 已写好，补发 `onError` 与 `task.failed`。其余失败由收尾流程通知，不走这里。
    pub(super) async fn announce_failure(&self, task_id: &str) {
        let task = match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) if task.status == 4 => task,
            Ok(_) => return,
            Err(error) => {
                crate::logger::report_error("download-manager", "load failed task", &error);
                return;
            }
        };
        #[cfg(feature = "plugins")]
        if let Some(plugins) = &self.plugin_manager {
            plugins
                .notify(crate::plugin::PluginEvent::Error {
                    task_id: task.task_id.clone(),
                    url: task.url.clone(),
                    message: task.error_message.clone(),
                })
                .await;
        }
        let event = self.webhook_event_from_task(crate::model::WebhookEventKind::TaskFailed, &task);
        self.sink.emit(EngineEvent::TaskChanged(Box::new(task)));
        self.emit_task_event(event);
    }

    /// 大文件残留要整份读一遍，放到 actor 外；日志在清完之前一直挡着该任务的恢复、删除与编辑，
    /// 期间的恢复请求在清完后补上。
    /// 没收拾成的隔一阵再试（旧文件被别的程序占用、盘还没挂上），`first_wait` 后开始。
    pub(super) fn spawn_relocation_recovery(&self, task_id: String, first_wait: Duration) {
        const RETRY_WAITS: [Duration; 4] = [
            Duration::from_secs(30),
            Duration::from_secs(120),
            Duration::from_secs(600),
            Duration::from_secs(1800),
        ];
        let Some(guard) = self.relocation_jobs.begin(&task_id) else {
            return;
        };
        let db = self.db.clone();
        let settled = self.relocation_tx.clone();
        tokio::spawn(async move {
            let cancel = guard.token();
            let waits = std::iter::once(first_wait).chain(RETRY_WAITS);
            for wait in waits {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = tokio::time::sleep(wait) => {}
                }
                match crate::task_edit::storage::recover_task(&db, &task_id, &cancel).await {
                    Ok(()) => break,
                    Err(error) => {
                        crate::log_error!("[task-edit] retain journal of {task_id}: {error}");
                    }
                }
            }
            drop(guard);
            if settled.send(task_id).is_err() {
                tracing::debug!("relocation recovery receiver closed");
            }
        });
    }

    pub async fn load_and_send_all_tasks(&mut self) {
        match self.db.list_config_with_prefix("recording_seal_").await {
            Ok(rows) => {
                for (key, _) in rows {
                    if let Some(id) = key.strip_prefix("recording_seal_")
                        && !self.runs.is_active(id)
                        && !self.runs.is_stopping(id)
                        && !self.uncommitted.contains_key(id)
                        && !self
                            .after_commits
                            .get(id)
                            .is_some_and(|done| !done.is_cancelled())
                    {
                        let db = self.db.clone();
                        let task = id.to_owned();
                        self.spawn_after_commit(
                            id,
                            crate::downloader::outcome::AfterCommit::recording(async move {
                                if let Err(error) = crate::recording::journal::reconcile(&db, &task).await {
                                    tracing::warn!(%error, task_id = %task, "isolated unfinished recording publication");
                                }
                            }),
                        );
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "cannot enumerate pending recording deliveries"),
        }
        // 启动时将残留的 downloading/pending 状态矫正为 paused（仅首次执行）
        // 后续由 create_task / batch_create 触发时不重复重置，避免将刚插入的
        // pending 任务误改为 paused 导致前端显示"已暂停"
        let is_first_run = !self.startup_reset_done;
        let mut reset_ids: Vec<String> = Vec::new();
        // 启动装载只有这一次机会：库暂时被占用就放弃，定时任务、续种与自动恢复整个会话都不会跑。
        let mut retries = if is_first_run {
            STARTUP_RETRY_DELAYS.iter()
        } else {
            [].iter()
        };
        if is_first_run {
            reset_ids = loop {
                match self.db.reset_incomplete_tasks_to_paused().await {
                    Ok(ids) => break ids,
                    Err(error) => {
                        crate::logger::report_error(
                            "download-manager",
                            "reset startup task statuses",
                            &error,
                        );
                        let Some(delay) = retries.next() else {
                            return;
                        };
                        tokio::time::sleep(*delay).await;
                    }
                }
            };
            // 上次中断的数据搬移先做完：后面的 staging 扫描与续种都按搬好之后的位置进行。
            #[cfg(feature = "bt")]
            self.recover_bt_moves().await;
            let (deferred, failed) = crate::task_edit::storage::recover_at_startup(&self.db).await;
            for task_id in deferred {
                self.spawn_relocation_recovery(task_id, Duration::ZERO);
            }
            for task_id in failed {
                self.spawn_relocation_recovery(task_id, RELOCATION_RETRY_WAIT);
            }
        }

        let order_db = self.db.clone();
        let order = order_db.lock_event_order().await;
        #[cfg_attr(not(feature = "bt"), allow(unused_mut))]
        let mut tasks = loop {
            match self.db.load_all_tasks().await {
                Ok(t) => break t,
                Err(error) => {
                    crate::logger::report_error("download-manager", "load task snapshot", &error);
                    let Some(delay) = retries.next() else {
                        return;
                    };
                    tokio::time::sleep(*delay).await;
                }
            }
        };

        // 启动清扫：重复种子占位任务的删除发生在 on_task_done（标记写库
        // 之后）——若进程在两者之间被杀，会残留一条裸标记文案的 error 行。
        // 标记行本就注定删除，这里补删（仅首次执行）。
        if is_first_run {
            self.startup_reset_done = true;
            self.scheduled_tasks = tasks
                .iter()
                .filter(|t| t.status != 3 && t.properties.scheduled_at > 0)
                .map(|t| (t.task_id.clone(), t.properties.scheduled_at))
                .collect();
            #[cfg(feature = "bt")]
            {
                let mut orphans: Vec<String> = tasks
                    .iter()
                    .filter(|t| {
                        t.status == 4
                            && t.error_message
                                .starts_with(bt_downloader::DUPLICATE_TORRENT_MSG_PREFIX)
                    })
                    .map(|t| t.task_id.clone())
                    .collect();
                if !orphans.is_empty() {
                    let mut removed = 0;
                    for index in 0..orphans.len() {
                        let tid = &orphans[index];
                        log_info!(
                            "[manager] startup: removing orphan duplicate-torrent placeholder {}",
                            tid
                        );
                        match self.db.delete_duplicate_torrent_task(tid).await {
                            Ok(sources) => {
                                #[cfg(feature = "plugins")]
                                self.pending_failure_diagnostics.remove(tid);
                                self.broadcast_deleted_rss_sources(sources).await;
                                orphans.swap(removed, index);
                                removed += 1;
                            }
                            Err(e) => {
                                log_info!("[manager] startup duplicate cleanup {}: {}", tid, e)
                            }
                        }
                    }
                    orphans.truncate(removed);
                    tasks.retain(|t| !orphans.contains(&t.task_id));
                }
            }
        }

        // On the very first call (app startup), scan all known save directories
        // for orphaned BT staging directories left behind by a previous session
        // that crashed or was force-killed before cleanup could run.
        //
        // We do this here because:
        //   1. All live task IDs are now known (just loaded from DB above).
        //   2. The BT session has not yet (re-)started any downloads, so no
        //      staging directory is currently being written to.
        //   3. `startup_reset_done` gates this to a single execution per
        //      process lifetime, matching the intent of the startup-only reset.
        #[cfg(feature = "bt")]
        let mut renamed: Vec<(String, String)> = Vec::new();
        #[cfg(feature = "bt")]
        if is_first_run {
            'startup_cleanup: {
                // ---------------------------------------------------------------
                // Startup staging-directory cleanup — three cases handled in one
                // pass over all known save directories:
                //
                // A) staging dir belongs to a COMPLETED BT task
                //    → The real file was already moved to its final location.
                //      The staging dir should be empty (or contain only librqbit
                //      placeholder files).  Delete it unconditionally.
                //      Exception: if the move was interrupted (app crash between
                //      stats.finished and move_path), rescue the file first.
                //
                // B) staging dir belongs to a PENDING/DOWNLOADING/PAUSED task
                //    → Active download in progress (or paused mid-way).
                //      Leave it alone — the downloader needs it.
                //
                // C) staging dir has no matching task in the DB (orphan)
                //    → 可能由仅删记录留下；只清空壳，不能删除用户保留的数据。
                // ---------------------------------------------------------------

                // Build per-task lookups we need during the directory scan.
                // task_id → (status, save_dir, file_name, total_bytes)
                let task_map: std::collections::HashMap<&str, (i32, &str, &str, i64)> = tasks
                    .iter()
                    .filter(|t| is_bt_url(&t.url))
                    .map(|t| {
                        (
                            t.task_id.as_str(),
                            (
                                t.status,
                                t.save_dir.as_str(),
                                t.file_name.as_str(),
                                t.total_bytes,
                            ),
                        )
                    })
                    .collect();

                // Collect every unique save_dir (including the global default so
                // we catch staging dirs whose DB record was hard-deleted).
                let mut save_dirs: std::collections::HashSet<&str> =
                    std::collections::HashSet::new();
                save_dirs.insert(self.default_save_dir.as_str());
                for t in &tasks {
                    save_dirs.insert(t.save_dir.as_str());
                }

                // Identify completed BT tasks whose staging dir still exists so
                // we can attempt a rescue move before unconditional cleanup.
                // Owned tuples:rescue 内含 move_path(最坏 2s 瞬时锁重试退避),
                // 必须经 spawn_blocking 跑,不能在 current_thread runtime 上同步
                // 阻塞(会冻结进度上报/FFI 响应)。
                let mut rescue_input: Vec<(String, String, String)> = Vec::new();
                for (&id, (status, save_dir, file_name, _)) in &task_map {
                    if *status != 3 || self.bt_move_running(id) {
                        continue;
                    }
                    // 有边车说明文件已全部搬完才记的完成：剩下的只是未选文件的边界字节，成品被
                    // 用户移走时也不能拿它顶替。
                    let sidecar = crate::bt_partfile::sidecar_path(&self.app_data_dir, id);
                    if tokio::fs::try_exists(sidecar).await.unwrap_or(false) {
                        continue;
                    }
                    let stage = bt_downloader::bt_stage_dir(save_dir, id);
                    if tokio::fs::try_exists(stage).await.unwrap_or(false) {
                        rescue_input.push((
                            id.to_string(),
                            save_dir.to_string(),
                            file_name.to_string(),
                        ));
                    }
                }

                // Build total_bytes lookup for DB update after rescue.
                let total_bytes_map: std::collections::HashMap<&str, i64> = task_map
                    .iter()
                    .map(|(&id, (_, _, _, tb))| (id, *tb))
                    .collect();

                if !rescue_input.is_empty() {
                    // 采集**未完成**任务的活跃完成哨兵(bt_completion_top_*),
                    // 按 save_dir 归组(小写折叠)。errored mid-completion 的任务
                    // 重启恢复后会带哨兵重试完成移动,rescue 的 dedup 必须避开这
                    // 些已声明的名字,否则对方重试复用哨兵会 merge/覆盖进 rescue
                    // 出的产物(跨任务哨兵劫持)。status==3 任务的哨兵已在完成
                    // 路径删除,残留即孤儿,无需排除——其名字已落盘,磁盘 dedup
                    // 自然避开。
                    let mut rescue_claims: std::collections::HashMap<
                        String,
                        std::collections::HashSet<String>,
                    > = std::collections::HashMap::new();
                    let rows = match self.db.list_config_with_prefix("bt_completion_top_").await {
                        Ok(rows) => rows,
                        Err(error) => {
                            crate::logger::report_warning(
                                "download-manager",
                                "load staging recovery ownership claims",
                                &error,
                            );
                            break 'startup_cleanup;
                        }
                    };
                    for (key, value) in rows {
                        let Some(tid) = key.strip_prefix("bt_completion_top_") else {
                            continue;
                        };
                        if let Some((_, save_dir, _, _)) = task_map.get(tid) {
                            rescue_claims
                                .entry((*save_dir).to_string())
                                .or_default()
                                .insert(value.to_lowercase());
                        }
                    }
                    let rescued = match tokio::task::spawn_blocking(move || {
                        bt_downloader::rescue_stranded_staging_files(&rescue_input, &rescue_claims)
                    })
                    .await
                    {
                        Ok(rescued) => rescued,
                        Err(error) => {
                            if error.is_cancelled() {
                                tracing::debug!("startup staging recovery worker cancelled");
                            } else {
                                crate::logger::report_error(
                                    "download-manager",
                                    "join startup staging recovery worker",
                                    &error,
                                );
                            }
                            break 'startup_cleanup;
                        }
                    };
                    for (task_id, final_name) in rescued {
                        let tb = total_bytes_map.get(task_id.as_str()).copied().unwrap_or(0);
                        if let Err(e) = self
                            .db
                            .update_task_file_info(&task_id, &final_name, tb)
                            .await
                        {
                            log_info!(
                                "[manager] rescue: failed to update file_name for {}: {}",
                                task_id,
                                e
                            );
                        } else {
                            log_info!(
                                "[manager] rescue: updated file_name → '{}' for task {}",
                                final_name,
                                task_id
                            );
                            renamed.push((task_id, final_name));
                        }
                    }
                }

                let save_dirs = save_dirs.into_iter().map(str::to_owned).collect();
                tokio::spawn(startup_cleanup::remove_stale_stage_dirs(
                    self.db.clone(),
                    self.stage_gate.clone(),
                    save_dirs,
                ));
            }
        }

        #[cfg(feature = "bt")]
        for (task_id, name) in renamed {
            if let Some(task) = tasks.iter_mut().find(|task| task.task_id == task_id) {
                task.file_name = name;
            }
        }

        // 分段恢复复用快照的顺序和总大小，不持事件顺序锁等磁盘。
        let task_snapshots: Vec<(String, i64)> = tasks
            .iter()
            .map(|t| (t.task_id.clone(), t.total_bytes))
            .collect();

        self.sink.emit(EngineEvent::TasksSnapshot(tasks));
        drop(order);

        for batch in task_snapshots.chunks(500) {
            self.send_segment_batch(batch).await;
        }
        if is_first_run {
            // 文件跟踪：仅进程启动时扫一次；运行期检测交给 RescanFiles（桌面/
            // 移动聚焦）与 headless 定时器两条专属触发路径。
            self.spawn_file_scan();
            // 自动清理不删正在归档的记录，先登记。
            #[cfg(all(feature = "bt", feature = "plugins"))]
            self.resume_pending_archives().await;
            self.purge_expired_completed_records(true).await;
            // 残留做种态先归一化为 UserStopped（崩溃安全底线），随后按
            // `bt_auto_reseed` 决定是否自动重新挂载。会话或配置失败时
            // auto_reseed 把做种态写回排队，查询和下一轮启动都能看到。
            #[cfg(feature = "bt")]
            let reseed_unmarked = {
                let stale = self.reset_stale_seeding().await;
                self.auto_reseed_on_start(stale).await
            };
            #[cfg(not(feature = "bt"))]
            let reseed_unmarked: Vec<String> = Vec::new();
            // 写上排队的被查询排除。这里只跳过没写上的 id。明确关闭自动续种
            // 或挂载已落成停止原因的记录在这一轮删掉。
            self.purge_expired_completed_records_except(true, &reseed_unmarked)
                .await;
            // 启动恢复只是把上次的占用状态接回来，不是「队列开始」，静默登记占用。
            self.restoring_on_start = true;
            let interrupted = reset_ids.clone();
            self.resume_on_start(reset_ids).await;
            let waiting: Vec<String> = self.edit_resumes.keys().cloned().collect();
            self.listed_resumes = waiting.iter().cloned().collect();
            if let Err(error) = self.db.keep_startup_resume(&waiting).await {
                crate::logger::report_error(
                    "download-manager",
                    "clear startup resume list",
                    &error,
                );
                // 库里仍是整份旧名单：之后暂停这些任务时照样要撤下。
                self.listed_resumes.extend(interrupted);
            }
            self.sync_queue_occupancy();
            self.restoring_on_start = false;
        }
    }

    /// 批量操作（启停队列/组暂停恢复/全局暂停恢复）尾部的单次任务快照广播。
    /// 对比 [`Self::load_and_send_all_tasks`]：不做启动矫正、不逐任务重发分段
    /// 数据——N 任务只产生一条 [`EngineEvent::TasksSnapshot`]。
    pub async fn send_tasks_snapshot(&self) {
        // 读库与发出必须在同一次持门内完成，否则读库后才完成的任务会被这份
        // 旧快照回退成「下载中」，见 `Db::lock_event_order`。
        let _order = self.db.lock_event_order().await;
        match self.db.load_all_tasks().await {
            Ok(mut tasks) => {
                // 暂停先写进库，worker 可能还在写盘或封装录制。停下之后才算暂停，由
                // `finish_pending_pause` 发最后一帧；提前说停了，手机会收掉让它继续运行的前台服务。
                for task in &mut tasks {
                    if task.status == 2 && self.runs.is_stopping(&task.task_id) {
                        task.status = 1;
                    }
                }
                self.sink.emit(EngineEvent::TasksSnapshot(tasks));
            }
            Err(e) => log_info!("[manager] send_tasks_snapshot error: {}", e),
        }
    }

    pub(super) async fn send_segments_from_db(&self, task_id: &str, total_bytes: i64) {
        self.send_segment_batch(&[(task_id, total_bytes)]).await;
    }

    async fn send_segment_batch(&self, tasks: &[(impl AsRef<str> + Sync, i64)]) {
        let ids = tasks.iter().map(|(id, _)| id.as_ref());
        let mut groups = match self.db.segment_distributions(ids).await {
            Ok(groups) => groups,
            Err(error) => {
                crate::logger::report_warning(
                    "download-manager",
                    "load persisted segment progress",
                    &error,
                );
                return;
            }
        };
        for (id, total_bytes) in tasks {
            let Some((task_id, group)) = groups.remove_entry(id.as_ref()) else {
                continue;
            };
            let group = match group {
                Ok(group) => group,
                Err(error) => {
                    tracing::warn!(%task_id, %error, "invalid persisted segment progress");
                    continue;
                }
            };
            let mut segments = group.segments;
            // 音频轨段行从零开始，分布图用任务坐标，视频成品对应一个已完成前缀段。
            if let Some(video) = group.video
                && let Some(base) = Self::completed_video_size(&video).await
            {
                for segment in &mut segments {
                    segment.start_byte += base;
                    segment.end_byte += base;
                }
                segments.insert(
                    0,
                    SegmentDetail {
                        index: -1,
                        start_byte: 0,
                        end_byte: base - 1,
                        downloaded_bytes: base,
                    },
                );
            }
            self.sink.emit(EngineEvent::SegmentProgress {
                task_id,
                total_bytes: *total_bytes,
                segment_count: segments.len() as i32,
                segments,
            });
        }
    }

    async fn completed_video_size(video: &Path) -> Option<i64> {
        let mut temporary = video.as_os_str().to_owned();
        temporary.push(crate::path_guard::TEMP_EXT);
        match tokio::fs::try_exists(temporary).await {
            Ok(false) => {}
            Ok(true) => return None,
            Err(error) => {
                tracing::warn!(%error, "cannot check temporary video");
                return None;
            }
        }
        match tokio::fs::metadata(video).await {
            Ok(metadata) => i64::try_from(metadata.len()).ok().filter(|size| *size > 0),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                tracing::warn!(%error, "cannot read completed video size");
                None
            }
        }
    }

    /// Emit a `TaskProgress` event for `task_id` using the latest DB row.
    /// `speed` is always reported as 0 because this helper is used for
    /// paused / completed / seeding transitions where no download speed exists.
    pub(super) async fn emit_progress_from_db(
        &self,
        task_id: &str,
        status: i32,
        seeding_status: i32,
        seeding_message: &str,
        upload_speed_bps: i64,
    ) {
        if let Ok(Some(t)) = self.db.load_task_by_id(task_id).await {
            self.sink.emit(EngineEvent::TaskProgress {
                task_id: task_id.to_string(),
                status,
                downloaded_bytes: t.downloaded_bytes,
                total_bytes: t.total_bytes,
                speed: 0,
                file_name: t.file_name.clone(),
                save_dir: t.save_dir.clone(),
                url: t.url.clone(),
                error_message: String::new(),
                upload_speed_bps,
                uploaded_bytes: t.uploaded_bytes,
                seeding_status,
                seeding_message: seeding_message.to_string(),
                seeding_time_secs: t.seeding_time_secs,
            });
        }
    }

    /// eD2K 任务实况：源、查询过的服务器、Kad 节点、块进度与本机网络状态
    /// （见 [`crate::ed2k::task_status`]）。
    ///
    /// # Errors
    /// 任务不存在、不是 eD2K 任务或读库失败。
    #[cfg(feature = "ed2k")]
    pub async fn ed2k_status(
        &self,
        task_id: &str,
    ) -> Result<crate::ed2k::status::Ed2kStatusView, crate::ed2k::status::StatusError> {
        use crate::ed2k::status::StatusError;
        let task = self
            .db
            .load_task_by_id(task_id)
            .await
            .map_err(|error| StatusError::Operation(format!("{error:#}")))?
            .ok_or_else(|| StatusError::InvalidArgument("task not found".to_owned()))?;
        crate::ed2k::task_status(&self.db, &task).await
    }

    pub(super) async fn rename_task_files(
        &self,
        t: &TaskInfo,
        new_name: &str,
    ) -> Result<(), String> {
        let task_id = &t.task_id;
        async fn rollback_rename(
            db: &Db,
            task: &TaskInfo,
            video: Option<&crate::db::DashRawVideo>,
            paths: &[Option<(&Path, &Path)>; 4],
            moved: &[Option<rename::Source>; 4],
            mut primary: String,
        ) -> String {
            let mut incomplete = false;
            for (index, pair) in paths.iter().enumerate().rev() {
                let (Some(source), Some((old, new))) = (&moved[index], pair) else {
                    continue;
                };
                if let Err(error) = source.publish(new, old).await {
                    crate::logger::report_error(
                        "download-manager",
                        "roll back task rename",
                        &error,
                    );
                    incomplete = true;
                    primary.push_str(&format!(
                        "; rollback {} -> {}: {error}",
                        new.display(),
                        old.display()
                    ));
                } else if index == 0
                    && let Some(video) = video
                {
                    let rebound = async {
                        let video = video.renamed(old).await?;
                        db.record_dash_video_output(
                            &task.task_id,
                            &task.file_name,
                            &video.encode()?,
                        )
                        .await
                    };
                    if let Err(error) = rebound.await {
                        incomplete = true;
                        primary.push_str(&format!("; restore DASH checkpoint: {error}"));
                    }
                }
            }
            if incomplete && let Err(error) = db.quarantine_failed_rename(&task.task_id).await {
                primary.push_str(&format!("; quarantine: {error:#}"));
            }
            primary
        }

        let dir = PathBuf::from(&t.save_dir);
        let old_path = dir.join(&t.file_name);
        let new_path = dir.join(new_name);
        let old_temp = download_temp_path(&t.save_dir, &t.file_name);
        let reservation = ReservedTempPath::try_new(
            &self.reserved_temp_paths,
            download_temp_path(&t.save_dir, new_name),
        )
        .ok_or("target-exists")?;
        let safe_source = is_safe_file_name(&t.file_name);
        if safe_source {
            downloader::recover_http_checksum_discard(&self.db, task_id, &t.save_dir, &t.file_name)
                .await
                .map_err(|error| format!("rename: {error}"))?;
        }
        // 自己的文件被外部移走后，别的任务可能刚把成品落在同一路径，放锁前才登记归属：
        // 查归属到改名都握着锁。
        let _publication =
            tokio::time::timeout(RENAME_LOCK_TIMEOUT, self.db.lock_reuse_publication())
                .await
                .map_err(|_| "edit-busy")?;
        // 没写过文件的任务只有候选名：同名的成品或残片是别人的，只改库。
        let owned = self
            .db
            .load_cleanup_task(task_id)
            .await
            .map_err(|error| format!("db: {error:#}"))?
            .ok_or("not-found")?;
        let owns_primary = t.status == 3
            || self
                .published_before_completion(&owned, &old_path)
                .await
                .map_err(|error| format!("rename: {error:#}"))?;
        let owns_partial = super::owns_main_partial(&owned, self.checksum_preludes.get(task_id))
            && (owned.http_partial_name.is_empty()
                || dir.join(&owned.http_partial_name) == old_temp);
        let [audio, audio_partial] = self.registered_audio_moves(t, &dir, new_name).await?;
        let paths: [Option<(&Path, &Path)>; 4] = [
            Some((&old_path, &new_path)),
            Some((&old_temp, &reservation.path)),
            audio
                .as_ref()
                .map(|(old, new)| (old.as_path(), new.as_path())),
            audio_partial
                .as_ref()
                .map(|(old, new)| (old.as_path(), new.as_path())),
        ];
        let mut planned: [Option<rename::Source>; 4] = std::array::from_fn(|_| None);
        let mut moved = std::array::from_fn(|_| None);
        // Validate every destination before moving any source.
        for (index, pair) in paths.iter().enumerate() {
            if let Some((old, new)) = pair
                && old != new
            {
                if self.db.is_bt_move_path(new).await
                    || (safe_source && self.db.is_bt_move_path(old).await)
                {
                    return Err("edit-busy".into());
                }
                // A finished task no longer owns the old partial, but another
                // worker's destination partial must still block the rename.
                let owned = match index {
                    0 => owns_primary,
                    1 => owns_partial,
                    _ => true,
                };
                let exists = safe_source
                    && tokio::fs::try_exists(old)
                        .await
                        .map_err(|error| format!("rename: {error}"))?;
                let present = owned && exists;
                // Primary names must also be unoccupied for a DB-only rename.
                if index >= 2 || present {
                    if !present {
                        continue;
                    }
                    let excluded = std::slice::from_ref(task_id);
                    let old_name =
                        crate::path_guard::file_name(old).map_err(|_| "invalid-original-name")?;
                    let new_name = crate::path_guard::file_name(new).map_err(|_| "invalid-name")?;
                    if file_owned_by_others(&self.db, &t.save_dir, old_name, excluded).await {
                        return Err("shared-source-file".into());
                    }
                    if file_name_claimed_by_others(&self.db, &t.save_dir, new_name, excluded).await
                    {
                        return Err("target-exists".into());
                    }
                }
                // 只改库时旧名处可能是别人的文件：仅大小写不同的新名仍指向它，不算新的冲突。
                let alias = Self::check_rename_destination(old, new, exists).await?;
                if present {
                    planned[index] = Some(
                        rename::Source::open(old, alias)
                            .await
                            .map_err(|e| format!("rename: {e}"))?,
                    );
                }
            }
        }
        let raw_video = if planned[0].is_some() {
            self.db
                .dash_pair_video_checkpoint(task_id)
                .await
                .map_err(|error| format!("db: {error}"))?
                .validated(&old_path)
                .await
                .map_err(|error| format!("rename: {error}"))?
        } else {
            None
        };
        for (index, pair) in paths.iter().enumerate() {
            if let Some(source) = planned[index].take()
                && let Some((old, new)) = pair
            {
                if let Err(error) = source.publish(old, new).await {
                    let message = if error.kind() == std::io::ErrorKind::AlreadyExists {
                        "target-exists".to_owned()
                    } else {
                        format!("rename: {error}")
                    };
                    return Err(rollback_rename(
                        &self.db,
                        t,
                        raw_video.as_ref(),
                        &paths,
                        &moved,
                        message,
                    )
                    .await);
                }
                moved[index] = Some(source);
            }
        }
        let renamed: [_; 4] = std::array::from_fn(|i| moved[i].as_ref().and(paths[i]));
        let persist = async {
            let new_video = match &raw_video {
                Some(video) => Some(video.renamed(&new_path).await?),
                None => None,
            };
            self.db
                .rename_task_outputs(t, new_name, &renamed, new_video.as_ref())
                .await
        };
        if let Err(error) = persist.await {
            return Err(rollback_rename(
                &self.db,
                t,
                raw_video.as_ref(),
                &paths,
                &moved,
                format!("rename: {error}"),
            )
            .await);
        }
        Ok(())
    }
}
