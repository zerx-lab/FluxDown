//! 成品文件状态：缺失扫描、清除文件与缺失重下。

use super::DownloadManager;
use super::browser::is_browser_only_scheme;
use super::content_reuse;
use super::deletion::BatchDeleteMode;
use super::deletion::BatchDeletePlan;
use super::deletion::DELETE_FILE_CLEANUP_TIMEOUT;
use super::deletion::MISSING_CLEANUP_BATCH;
use super::deletion::protect_reused_outputs;
use super::emit_directory_updates;
use super::is_bt_url;
use crate::db::Db;
use crate::error::DbError;
use crate::events::EngineEvent;
use crate::events::EventSink;
use crate::events::TaskDirectoryUpdate;
use crate::logger::log_info;
use crate::model::FileClearState;
use crate::model::TaskInfo;
use crate::path_guard::is_safe_file_name;
use crate::path_guard::task_target_path;
use futures_util::StreamExt;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio::sync::OwnedMutexGuard;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// 文件跟踪扫描的并发上限。`try_exists` 内部走 tokio blocking 线程池，限流以
/// bound 该共享池占用，防慢盘/网络盘扫描饿死并发下载 IO。
pub(super) const FILE_SCAN_CONCURRENCY: usize = 64;

/// 单次文件存在性探测的超时（秒），防失联网络盘把整批扫描拖住到 OS 默认
/// 重试时长。
pub(super) const FILE_SCAN_STAT_TIMEOUT_SECS: u64 = 5;

/// 文件跟踪：返回（已丢失，是否为目录），`None` 表示本次无法判断。
/// 出现 I/O 错误、超时或权限不足时保持原
/// 标志不变，避免把「临时不可访问」误判为「已删除」（防误报）；掉盘等瞬时
/// 误报由「双向自愈」（下轮探到存在即翻回）兜底。
pub(super) async fn probe_artifact(path: &Path) -> Option<(bool, bool)> {
    match tokio::time::timeout(
        std::time::Duration::from_secs(FILE_SCAN_STAT_TIMEOUT_SECS),
        tokio::fs::metadata(path),
    )
    .await
    {
        Ok(Ok(metadata)) => Some((false, metadata.is_dir())),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Some((true, false)),
        _ => None,
    }
}

// Run before the first task snapshot. Recovery only observes the path; it never
// unlinks a file that may have been replaced while the engine was stopped.
pub(crate) async fn recover_pending_file_clears(db: &Db) -> Result<(), DbError> {
    for (id, save_dir, file_name) in db.pending_task_file_clears().await? {
        if let Some(removed) = probe_pending_file_clear(&save_dir, &file_name).await {
            db.finish_task_file_clear(&id, removed).await?;
        }
    }
    Ok(())
}

pub(super) async fn probe_pending_file_clear(save_dir: &str, file_name: &str) -> Option<bool> {
    let path = task_target_path(save_dir, file_name)?;
    let probe = async {
        match tokio::fs::symlink_metadata(&path).await {
            Ok(_) => Some(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A detached volume or unreachable parent is not evidence of unlink.
                let parent = path.parent()?;
                tokio::fs::metadata(parent)
                    .await
                    .ok()?
                    .is_dir()
                    .then_some(true)
            }
            Err(_) => None,
        }
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(FILE_SCAN_STAT_TIMEOUT_SECS),
        probe,
    )
    .await
    .ok()
    .flatten()
}

/// A timed-out wait cannot stop a running unlink. Move the publication guard
/// into the blocking work, not just the async future waiting for it.
pub(super) fn spawn_file_clear_worker<T: Send + 'static>(
    publication: OwnedMutexGuard<()>,
    work: impl FnOnce() -> T + Send + 'static,
) -> JoinHandle<(OwnedMutexGuard<()>, T)> {
    tokio::task::spawn_blocking(move || {
        let result = work();
        (publication, result)
    })
}

/// 文件跟踪：并发探测所有 completed 任务的目标文件是否仍在磁盘上，把变化
/// 落库并通过 [`EngineEvent::FileMissingChanged`] 上报。仅由
/// [`DownloadManager::spawn_file_scan`] 在 detached task 中调用；`scanning`
/// 标志确保同一时刻只有一个扫描在跑。双向判定（探到存在即把标志翻回 false），
/// 无棘轮，文件移回后自愈。
pub(super) async fn scan_missing_files(
    db: Db,
    sink: Arc<dyn EventSink>,
    scanning: Arc<AtomicBool>,
    auto_delete: bool,
    cleanup_tx: mpsc::Sender<Vec<String>>,
) {
    // 防重叠：已有扫描在跑就直接返回。
    if scanning.swap(true, Ordering::SeqCst) {
        return;
    }
    // RAII 复位守卫：无论正常返回还是 panic 都把标志清回 false。
    struct ScanGuard(Arc<AtomicBool>);
    impl Drop for ScanGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    let _guard = ScanGuard(scanning);

    let rows = match db.load_file_tracking_rows().await {
        Ok(r) => r,
        Err(e) => {
            log_info!("[file-scan] load_file_tracking_rows error: {}", e);
            return;
        }
    };

    // 活跃任务（pending/downloading/preparing）占用的目标路径：避免正在重下
    // 同名文件时把旧的 completed 任务误判为丢失。
    let active_paths: HashSet<PathBuf> = rows
        .iter()
        .filter(|t| matches!(t.status, 0 | 1 | 5))
        .filter_map(|t| task_target_path(&t.save_dir, &t.file_name))
        .collect();

    // 只让固定数量的 stat future 同时存活。旧实现先为全部 completed 行构造
    // future，再用信号量限制实际探测；历史任务很多时，等待中的 future 本身
    // 会造成与任务数线性相关的瞬时分配。`buffered` 仍保持输入顺序。
    let leases = &db;
    let probe_futures = rows
        .into_iter()
        .filter(|t| t.status == 3)
        .filter_map(move |t| {
            let path = task_target_path(&t.save_dir, &t.file_name)?;
            if active_paths.contains(&path) {
                return None;
            }
            Some(async move {
                let (missing, is_directory) = probe_artifact(&path).await?;
                // 搬移途中成品可能已离开旧目录，新位置还没落库。查租约要解析路径，失联网络盘
                // 同样会卡住；超时按无法判断处理。
                if missing {
                    let moving = tokio::time::timeout(
                        std::time::Duration::from_secs(FILE_SCAN_STAT_TIMEOUT_SECS),
                        leases.is_bt_move_path(&path),
                    );
                    if !matches!(moving.await, Ok(false)) {
                        return None;
                    }
                }
                (missing != t.file_missing || (!missing && is_directory != t.is_directory))
                    .then_some((t, missing, is_directory))
            })
        });

    // 先收齐全部探测结果，再一次事务写回。逐条独立 UPDATE 在「外置盘掉线」
    // 这类上万条同时翻转的场景下是上万次独立事务（写锁往返 + WAL 追加）。
    let probes = futures_util::stream::iter(probe_futures)
        .buffered(FILE_SCAN_CONCURRENCY)
        .filter_map(std::future::ready);
    tokio::pin!(probes);
    let mut directory_updates = Vec::new();
    let mut missing_updates = Vec::new();
    while let Some((mut task, missing, is_directory)) = probes.next().await {
        if !missing && task.is_directory != is_directory {
            directory_updates.push(TaskDirectoryUpdate {
                task_id: task.task_id.clone(),
                save_dir: task.save_dir.clone(),
                file_name: task.file_name.clone(),
                is_directory,
            });
        }
        if task.file_missing != missing {
            task.file_missing = missing;
            missing_updates.push(task);
        }
    }
    match db.update_tasks_directory(directory_updates).await {
        Ok(updates) if !updates.is_empty() => {
            emit_directory_updates(&db, sink.as_ref(), updates).await;
        }
        Ok(_) => {}
        Err(error) => log_info!("[file-scan] directory update error: {error:#}"),
    }
    // 扫描期间被删、重下或搬走的行在库层被跳过，不进 changes。
    let changes = match db.update_tasks_file_missing(&missing_updates).await {
        Ok(c) => c,
        Err(e) => {
            log_info!("[file-scan] batch update error: {}", e);
            return;
        }
    };

    if !changes.is_empty() {
        // `file_missing_action == "delete"`：把本轮新判定为丢失的任务回流给
        // 宿主 actor 删除记录。通道满 = 上一批还没被消费，剩余分块直接丢弃，
        // 下一轮扫描会重新报告（无棘轮，不阻塞扫描）。
        if auto_delete {
            let gone: Vec<&str> = changes
                .iter()
                .filter(|(_, missing)| *missing)
                .map(|(id, _)| id.as_str())
                .collect();
            for batch in gone.chunks(MISSING_CLEANUP_BATCH) {
                if let Err(e) = cleanup_tx.try_send(batch.iter().map(|s| s.to_string()).collect()) {
                    log_info!("[file-scan] missing cleanup channel send failed: {}", e);
                    break;
                }
            }
        }
        // 事件照常发：UI 先看到 file_missing 状态变化，随后收到删除确认。
        // 与在途整表快照互斥，否则先读库、后发出的旧快照会盖掉它，见 `Db::lock_event_order`。
        let _order = db.lock_event_order().await;
        sink.emit(EngineEvent::FileMissingChanged(changes));
    }
}

impl DownloadManager {
    /// Update whether the periodic idle file-tracking scan is allowed to
    /// run while completely idle (config `idle_file_scan`, default `true`).
    /// `false` skips the scheduled scan when nothing is active or queued;
    /// window-focus / manual rescan triggers are unaffected.
    pub fn set_idle_file_scan(&mut self, on: bool) {
        self.idle_file_scan = on;
    }

    /// 启动一次后台「文件跟踪」扫描：检查所有已完成任务的目标文件是否仍在
    /// 磁盘上，把变化落库并通过 [`crate::events::EngineEvent::FileMissingChanged`]
    /// 上报。detached spawn，立即返回、不阻塞调用方；内部 `scanning` 标志避免
    /// 重叠扫描。由启动流程、桌面窗口聚焦（`RescanFiles`）、headless 定时器触发。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use std::sync::Arc;
    /// # use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};
    /// # use fluxdown_engine::bt_config::BtConfig;
    /// # use fluxdown_engine::proxy_config::ProxyConfig;
    /// # async fn run() -> Result<(), fluxdown_engine::EngineError> {
    /// # let config = EngineConfig { max_concurrent: 5, speed_limit_bps: 0, upload_limit_bps: 0, default_save_dir: "/tmp/downloads".to_string(), app_data_dir: "/tmp/fluxdown".to_string(), bt_config: BtConfig::default(), proxy_config: ProxyConfig::default(), user_agent: String::new(), data_dir_override: None, database_url: None };
    /// let engine = Engine::new(config, Arc::new(NoopSink), Arc::new(NoopSelection)).await?;
    /// engine.manager.spawn_file_scan();
    /// # Ok(())
    /// # }
    /// ```
    pub fn spawn_file_scan(&self) {
        let db = self.db.clone();
        let sink = self.sink.clone();
        let scanning = self.scanning.clone();
        let auto_delete = self.missing_file_auto_delete;
        let cleanup_tx = self.missing_cleanup_tx.clone();
        tokio::spawn(async move {
            scan_missing_files(db, sink, scanning, auto_delete, cleanup_tx).await;
        });
    }

    /// Restart a completed non-BT task with missing output, using its stored request.
    /// A rejected restart leaves the completed record unchanged.
    pub async fn restart_missing_task_file(
        &mut self,
        task_id: &str,
    ) -> Result<(), crate::error::DownloadError> {
        if self.try_restart_missing_task_file(task_id).await? {
            Ok(())
        } else {
            Err(crate::error::DownloadError::Other(
                "Task cannot be redownloaded now".into(),
            ))
        }
    }

    /// Returns `false` only when the task does not need a missing-file restart.
    /// The caller may use the legacy recreate path only in that case.
    pub async fn try_restart_missing_task_file(
        &mut self,
        task_id: &str,
    ) -> Result<bool, crate::error::DownloadError> {
        let unavailable =
            || crate::error::DownloadError::Other("Task cannot be redownloaded now".into());
        let task = self
            .db
            .load_task_by_id(task_id)
            .await?
            .ok_or_else(unavailable)?;
        if !matches!(task.status, 3 | 4)
            || task.record_flv
            || self.db.recording_journal(task_id).await?.is_some()
        {
            return Err(unavailable());
        }
        if self.redownload_worker_generation(task_id).is_some()
            || self.edit_jobs.is_running(task_id)
            || self.relocation_pending(task_id).await
        {
            return Err(unavailable());
        }
        if is_browser_only_scheme(&task.url) || is_browser_only_scheme(&task.origin_url) {
            return Err(crate::error::DownloadError::BrowserRequestRequired);
        }
        let pending = task.file_clear_state == FileClearState::Pending;
        if task.file_clear_state == FileClearState::RestartPending {
            // A replayed GET cannot stand in for the captured request.
            if !task.request_method.is_empty() {
                return Err(crate::error::DownloadError::BrowserRequestRequired);
            }
            self.resume_task(task_id).await;
            return Ok(true);
        }
        let mut preserve_shared_file = false;
        if task.status == 3 && !is_bt_url(&task.url) {
            preserve_shared_file = task.duplicate_download;
            if !preserve_shared_file
                && let Some(path) = task_target_path(&task.save_dir, &task.file_name)
            {
                preserve_shared_file =
                    crate::publication::is_linked_path(&self.db, &path, &[]).await;
            }
            preserve_shared_file |= content_reuse::task_has_linked_artifacts(&self.db, &task).await;
        }
        if !pending
            && !preserve_shared_file
            && (task.status != 3 || !task.file_missing || is_bt_url(&task.url))
        {
            // A replacement create cannot replay the captured request body.
            if !task.request_method.is_empty() {
                return Err(crate::error::DownloadError::BrowserRequestRequired);
            }
            return Ok(false);
        }
        if pending {
            if self.file_unlink_in_progress(task_id) {
                return Err(unavailable());
            }
            let removed = probe_pending_file_clear(&task.save_dir, &task.file_name)
                .await
                .ok_or_else(unavailable)?;
            self.db.finish_task_file_clear(task_id, removed).await?;
            if !removed {
                // A present output is not eligible for missing-file restart or recreation.
                return Err(unavailable());
            }
            self.emit_task_file_cleared(task_id);
        }

        // Completion releases the in-memory transaction, but the method remains in the DB.
        // Refuse a restart without the original request rather than falling back to GET.
        let method = self.db.load_task_request_method(task_id).await?;
        if !method.is_empty()
            && !self
                .replayable_requests
                .get(task_id)
                .is_some_and(|request| request.method == method)
        {
            return Err(crate::error::DownloadError::BrowserRequestRequired);
        }

        // Do not unlink anything here: the cleared name may now belong to another task.
        if !self
            .db
            .reset_missing_task_for_restart(task_id, preserve_shared_file)
            .await?
        {
            return Err(unavailable());
        }
        self.file_hash_jobs.cancel(task_id);
        if let Err(error) = self.db.reset_task_speed_history(task_id).await {
            crate::logger::report_error("download-manager", "reset speed history", &error);
        }
        self.resume_restarted_task(task_id, 0).await;
        Ok(true)
    }

    /// Remove the outputs of a completed non-BT task without resetting its history.
    pub async fn clear_task_file(
        &mut self,
        task_id: &str,
    ) -> Result<(), crate::error::DownloadError> {
        let unavailable =
            || crate::error::DownloadError::Other("Task output is not eligible for cleanup".into());
        if self
            .after_commits
            .get(task_id)
            .is_some_and(|done| !done.is_cancelled())
            && self.db.recording_journal(task_id).await?.is_some()
        {
            return Err(unavailable());
        }
        crate::recording::journal::reconcile(&self.db, task_id).await?;
        // A relocation can publish its destination before the stored path is updated.
        if self.edit_jobs.is_running(task_id) || self.relocation_pending(task_id).await {
            return Err(unavailable());
        }
        let task = self
            .db
            .load_task_by_id(task_id)
            .await?
            .ok_or_else(unavailable)?;
        if task.status != 3 || is_bt_url(&task.url) || !is_safe_file_name(&task.file_name) {
            return Err(unavailable());
        }
        // An interrupted clear is resolved by observing the path only; it must never unlink
        // again, because the name may have been taken by another task in the meantime.
        if task.file_clear_state == FileClearState::Pending {
            if self.file_unlink_in_progress(task_id) {
                return Err(unavailable());
            }
            match probe_pending_file_clear(&task.save_dir, &task.file_name).await {
                Some(true) => {
                    self.db.finish_task_file_clear(task_id, true).await?;
                    self.emit_task_file_cleared(task_id);
                    return Ok(());
                }
                // The output survived: fall through to a fresh, claim-checked clear.
                Some(false) => self.db.finish_task_file_clear(task_id, false).await?,
                None => return Err(unavailable()),
            }
        } else if task.file_missing {
            return Err(unavailable());
        }

        // 先拿锁再查归属：别的任务可能刚把成品落在同一路径，放锁前才登记归属。
        let publication = self.db.try_lock_reuse_publication().ok_or_else(|| {
            crate::error::DownloadError::Other(
                "File operations are busy; retry clearing the file after they finish".into(),
            )
        })?;
        let ids = [task.task_id];
        let BatchDeletePlan { mut files, .. } = self
            .plan_batch_deletion(&ids, BatchDeleteMode::Files)
            .await?;
        let mut files = files.remove(task_id).ok_or_else(unavailable)?;
        protect_reused_outputs(&self.db, &mut files, &ids).await;
        if !files.owns_final {
            return Err(unavailable());
        }
        if files.overlaps_move(&self.db, task_id, false).await {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "a BT storage move is using the output",
            )
            .into());
        }
        let path = PathBuf::from(&files.save_dir).join(&files.file_name);
        // A protocol or matching stem is not proof of ownership. The downloaders
        // register actual fallback outputs in the same artifact list as plugin outputs.
        self.file_hash_jobs.cancel(task_id);
        files.artifacts.retain(|artifact| artifact != &path);

        // Commit the intent first, then unlink the primary output: if it fails nothing else
        // has been touched yet. Probe only after the unlink worker has stopped.
        if !self.db.begin_task_file_clear(task_id).await? {
            return Err(unavailable());
        }
        let unlink = spawn_file_clear_worker(publication, move || std::fs::remove_file(path));
        let (publication, unlinked) = self
            .await_primary_file_unlink(task_id, unlink, DELETE_FILE_CLEANUP_TIMEOUT)
            .await?;
        let (removed, unlink_error) = match unlinked {
            Ok(()) => (Some(true), None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
                probe_pending_file_clear(&files.save_dir, &files.file_name).await,
                None,
            ),
            Err(error) => (
                probe_pending_file_clear(&files.save_dir, &files.file_name).await,
                Some(crate::error::DownloadError::from(error)),
            ),
        };
        match (removed, unlink_error) {
            (Some(true), _) => self.db.finish_task_file_clear(task_id, true).await?,
            (Some(false), error) => {
                self.db.finish_task_file_clear(task_id, false).await?;
                return Err(error.unwrap_or_else(unavailable));
            }
            // Unreachable parent or probe timeout: keep Pending for the next observation.
            (None, error) => return Err(error.unwrap_or_else(unavailable)),
        }

        let [_, audio] = files.audio_paths;
        if !files.artifacts.is_empty() || audio.is_some() {
            let deadline = tokio::time::Instant::now() + DELETE_FILE_CLEANUP_TIMEOUT;
            let mut cleanup = spawn_file_clear_worker(publication, move || {
                for artifact in files.artifacts.into_iter().chain(audio) {
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    if let Err(error) = std::fs::remove_file(artifact)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        crate::logger::report_warning(
                            "download-manager",
                            "clear derived output",
                            &error,
                        );
                    }
                }
            });
            match tokio::time::timeout_at(deadline, &mut cleanup).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    crate::logger::report_warning(
                        "download-manager",
                        "clear derived outputs",
                        &error,
                    );
                }
                Err(elapsed) => {
                    cleanup.abort();
                    crate::logger::report_warning(
                        "download-manager",
                        "clear derived outputs",
                        &elapsed,
                    );
                }
            }
        }
        self.emit_task_file_cleared(task_id);
        Ok(())
    }

    fn emit_task_file_cleared(&self, task_id: &str) {
        self.sink.emit(EngineEvent::FileMissingChanged(vec![(
            task_id.to_owned(),
            true,
        )]));
    }

    pub(super) fn check_file_clear_path_edit(&self, task: &TaskInfo) -> Result<(), String> {
        // Pending unlink and recovery must observe the same path. A queued restart
        // can still pick up edits, but a live prelude has already captured its path.
        match task.file_clear_state {
            FileClearState::Pending => Err("file-clear-pending".into()),
            FileClearState::RestartPending
                if self.runs.is_active(&task.task_id) || self.runs.is_stopping(&task.task_id) =>
            {
                Err("edit-busy".into())
            }
            _ => Ok(()),
        }
    }
}
