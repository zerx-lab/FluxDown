//! BT 任务的存储操作：重命名文件（`daemon.task.renameBtFile`）、强制重新校验
//! （`daemon.task.recheck`）与移动数据（`daemon.task.moveStorage`）。
//!
//! 会话里的任务交给 librqbit 当场处理（改名 / 重新校验）；不在会话里的任务直接改 staging
//! 里的文件，或以暂停态加入会话做一次校验。移动一律在会话之外进行：先把任务摘出会话
//! （释放文件句柄，保留快速恢复位图），再按 [`crate::bt_move`] 挪动保存目录下属于任务的
//! 顶层条目，落库新位置后恢复原来的运行状态。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use super::{
    DownloadManager, ReseedStart, SEEDING_STATUS_ACTIVE, SEEDING_STATUS_QUEUED, is_bt_url,
    is_magnet,
};
use crate::bt_downloader::{self, SharedBtSession, TorrentSource};
use crate::bt_move::{self, MoveError, MoveJournal};
use crate::bt_seeding::SeedingStopReason;
use crate::bt_task_files::{
    BtTaskOpError, format_rename_table, normalize_rename, parse_rename_table, rename_staged_file,
    with_renames,
};
use crate::bt_types::BtHandle;
use crate::db::Db;
use crate::logger::{log_info, log_warn};
use crate::model::TaskInfo;
use crate::path_guard::canonicalize_lenient;
use crate::path_guard::is_safe_file_name;
use crate::publication::linked_path_in;
use crate::task_edit::storage::{SyncDir, prepare_move_destination};
use crate::task_jobs::TaskJobGuard;

/// 移动期间做种任务显示的说明。
const MOVING_MESSAGE: &str = "moving data";

/// 启动时续搬最多等这么久；跨盘大文件转到后台，不拖住引擎就绪。
const STARTUP_MOVE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

// This journal is never an active move and does not block retry or deletion.
const MOVE_CLEANUP_PREFIX: &str = "bt_flat_move_cleanup_";

#[derive(serde::Deserialize, serde::Serialize)]
struct MoveMarkerCleanup<'a> {
    token: [u8; 16],
    from: std::borrow::Cow<'a, str>,
    to: std::borrow::Cow<'a, str>,
    #[serde(default)]
    directories: [Option<bt_downloader::FlatMoveDir>; 2],
    #[serde(default)]
    removed: [bool; 2],
}

impl MoveMarkerCleanup<'_> {
    fn clean(&mut self, save: impl Fn(&Self, bool) -> std::io::Result<()>) -> std::io::Result<()> {
        for (index, (dir, role)) in [(&self.from, "from"), (&self.to, "to")]
            .into_iter()
            .enumerate()
        {
            if self.removed[index] {
                continue;
            }
            let dir = Path::new(dir.as_ref());
            let observed = bt_downloader::FlatMoveDir::verify_marker_cleanup(
                dir,
                &self.token,
                role,
                self.directories[index].as_ref(),
            )?;
            if self.directories[index].as_ref() != Some(&observed) {
                // A surviving marker proves a remount. Persist the current
                // directory's identity before removing that last evidence.
                self.directories[index] = Some(observed);
                save(self, true)?;
            }
            self.directories[index]
                .as_ref()
                .ok_or(std::io::ErrorKind::InvalidData)?
                .clean_marker(dir, &self.token, role)?;
            self.removed[index] = true;
            save(self, false)?;
        }
        Ok(())
    }
}

/// [`DownloadManager::begin_bt_move`] 的结果。
pub enum BtMoveStart {
    /// 目标就是当前保存目录：无事可做。
    Unchanged,
    /// 任务刚被暂停、下载循环还在退出：稍后以同样的参数再调一次；放弃时调用
    /// [`DownloadManager::abandon_bt_move`]。
    Wait,
    /// 已开始：在 actor 之外 `await` 它，结果交回 [`DownloadManager::finish_bt_move`]。
    Started(BtMoveJob),
}

/// 在 actor 之外执行的搬移作业。
pub type BtMoveJob = Pin<Box<dyn Future<Output = BtMoveOutcome> + Send>>;

/// 搬移作业的结果，交回 actor 落库并恢复任务状态。
pub struct BtMoveOutcome {
    task_id: String,
    journal: MoveJournal,
    result: Result<(usize, Vec<Arc<Path>>), MoveError>,
    guard: Arc<TaskJobGuard>,
}

impl DownloadManager {
    /// 任务的数据是否正在搬移（搬移期间拒绝恢复 / 删除 / 改文件等操作）。
    pub(super) fn bt_move_running(&self, task_id: &str) -> bool {
        self.bt_moves.is_running(task_id) || self.edit_jobs.is_running(task_id)
    }

    pub(super) async fn bt_move_pending(&self, task_id: &str) -> bool {
        match self.db.get_config(&bt_move::journal_key(task_id)).await {
            Ok(None) => false,
            Ok(Some(_)) => {
                log_info!(
                    "[manager] resume {} ignored: finish moving its data before retrying",
                    task_id
                );
                true
            }
            Err(error) => {
                crate::logger::report_error("download-manager", "check pending BT move", &error);
                true
            }
        }
    }

    /// 读出可做存储操作的 BT 任务：不存在 / 不是 BT 任务为 `NotFound`，数据搬移中为
    /// `StateConflict`。
    async fn load_bt_task_for_op(&self, task_id: &str) -> Result<TaskInfo, BtTaskOpError> {
        let task = self
            .db
            .load_task_by_id(task_id)
            .await?
            .ok_or(BtTaskOpError::NotFound)?;
        if !is_bt_url(&task.url) {
            return Err(BtTaskOpError::NotFound);
        }
        if self.bt_move_running(task_id) {
            return Err(BtTaskOpError::StateConflict(
                "the task's data is being moved".to_owned(),
            ));
        }
        Ok(task)
    }

    /// 上次中断的搬移或改属性还没完成时数据分散在两处，不能在旧位置动文件。
    async fn require_settled_storage(&self, task_id: &str) -> Result<(), BtTaskOpError> {
        if self.relocation_pending(task_id).await || self.bt_move_pending(task_id).await {
            return Err(BtTaskOpError::StateConflict(
                "the task's data is being moved".to_owned(),
            ));
        }
        Ok(())
    }

    /// 重命名 BT 任务里的一个文件（`path` 是任务目录内的新相对路径，`/` 或 `\` 分隔）。会话
    /// 里的任务由 librqbit 当场挪动文件；不在会话里的任务直接挪 staging 里的文件（还没落盘
    /// 的只改记录）。重命名表落库，之后每次加入会话都带上。
    ///
    /// # Errors
    /// 任务不存在 / 不是 BT 任务（`NotFound`）；已完成、正在收尾 / 搬移、文件选择尚未确认或
    /// 还没有元数据（`StateConflict`）；路径无效或与其他文件冲突（`InvalidArgument`）；staging
    /// 里新路径已被别的文件占用（`Conflict`）。
    pub async fn rename_bt_file(
        &mut self,
        task_id: &str,
        index: u32,
        path: &str,
    ) -> Result<(), BtTaskOpError> {
        let task = self.load_bt_task_for_op(task_id).await?;
        if task.status == 3 {
            return Err(BtTaskOpError::StateConflict(
                "the download has already completed".to_owned(),
            ));
        }
        self.require_settled_storage(task_id).await?;
        if self.db.load_bt_selected_files(task_id).await?.is_none() {
            return Err(BtTaskOpError::StateConflict(
                "the files to download have not been chosen yet".to_owned(),
            ));
        }
        let (_levels, renames_text) = self
            .db
            .get_task_bt_file_state(task_id)
            .await?
            .unwrap_or_default();
        let mut table = parse_rename_table(&renames_text);
        let layout = self.stored_bt_layout(&task).await?;
        let _publication = self
            .db
            .try_lock_reuse_publication()
            .ok_or_else(|| BtTaskOpError::StateConflict("file operations are busy".to_owned()))?;
        let stage = bt_downloader::bt_stage_dir(&task.save_dir, task_id);
        if self.db.is_bt_move_path(&stage).await {
            return Err(BtTaskOpError::StateConflict(
                "the file is being moved".to_owned(),
            ));
        }
        let live = match &self.bt_session {
            Some(bt) if bt.cached_handle(task_id).await.is_some() => {
                Some(bt.rename_file(task_id, index, path).await?)
            }
            _ => None,
        };
        let normalized = match live {
            Some(normalized) => normalized,
            None => {
                let layout = layout.as_ref().ok_or_else(|| {
                    BtTaskOpError::StateConflict("the torrent metadata is not known yet".to_owned())
                })?;
                let current = with_renames(&layout.files, &table);
                let normalized = normalize_rename(&current, index, path, cfg!(windows))?;
                let from = usize::try_from(index)
                    .ok()
                    .and_then(|slot| current.get(slot))
                    .map(|file| file.path.clone())
                    .ok_or_else(|| {
                        BtTaskOpError::InvalidArgument(format!("file {index} does not exist"))
                    })?;
                if from != normalized {
                    let to = normalized.clone();
                    let moved =
                        tokio::task::spawn_blocking(move || rename_staged_file(&stage, &from, &to))
                            .await
                            .map_err(|error| {
                                BtTaskOpError::Operation(format!("rename worker failed: {error}"))
                            })?;
                    match moved {
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            return Err(BtTaskOpError::Conflict(format!(
                                "'{normalized}' already exists in the task's folder"
                            )));
                        }
                        Err(error) => {
                            return Err(BtTaskOpError::Operation(format!(
                                "failed to rename the file: {error}"
                            )));
                        }
                    }
                }
                normalized
            }
        };
        // 改回种子里的原路径就是撤销重命名：表里不留这一项。
        let published = layout.as_ref().and_then(|layout| {
            usize::try_from(index)
                .ok()
                .and_then(|slot| layout.files.get(slot))
                .map(|file| file.path.clone())
        });
        if published.as_deref() == Some(normalized.as_str()) {
            table.remove(&index);
        } else {
            table.insert(index, normalized.clone());
        }
        self.db
            .set_task_bt_file_renames(task_id, &format_rename_table(&table))
            .await?;
        if let Some(bt) = &self.bt_session {
            bt.register_file_renames(task_id, session_renames(&table))
                .await;
        }
        log_info!(
            "[manager] BT task {} file {} renamed to '{}'",
            task_id,
            index,
            normalized
        );
        Ok(())
    }

    /// 强制重新校验未完成的 BT 任务：丢弃已有进度记录，按 staging 里的数据全量重新校验，
    /// 之后回到原状态。下载中的任务在会话里当场校验（随后继续下载缺的部分）；暂停 / 出错的
    /// 任务以暂停态校验，结束后把新进度落库并广播，仍停在暂停。
    ///
    /// # Errors
    /// 任务不存在 / 不是 BT 任务（`NotFound`）；已完成（改用完整性校验）、尚未开始、正在
    /// 收尾 / 搬移、文件选择未确认或还没有元数据（`StateConflict`）；同一种子已由别的任务加入
    /// 会话（`Conflict`）；加入会话失败（`Operation`）。
    pub async fn recheck_bt_task(&mut self, task_id: &str) -> Result<(), BtTaskOpError> {
        let task = self.load_bt_task_for_op(task_id).await?;
        // 校验会在旧目录重建已搬走的文件，续搬时这些空白文件会盖掉新位置的数据。
        self.require_settled_storage(task_id).await?;
        // 数据已落位、完成状态等待补写：库里还不是完成，暂存目录却已搬空。
        if self.uncommitted.contains_key(task_id) {
            return Err(BtTaskOpError::StateConflict(
                "the download is being finalized".to_owned(),
            ));
        }
        match task.status {
            1 | 2 | 4 => {}
            3 => {
                return Err(BtTaskOpError::StateConflict(
                    "the download has already completed; use the integrity check instead"
                        .to_owned(),
                ));
            }
            _ => {
                return Err(BtTaskOpError::StateConflict(
                    "the download has not started yet".to_owned(),
                ));
            }
        }
        let selection = self
            .db
            .load_bt_selected_files(task_id)
            .await?
            .ok_or_else(|| {
                BtTaskOpError::StateConflict(
                    "the files to download have not been chosen yet".to_owned(),
                )
            })?;
        if self.bt_rebuild.is_some() {
            return Err(BtTaskOpError::StateConflict(
                super::bt_rebuild::REBUILDING_MESSAGE.to_owned(),
            ));
        }
        if self.bt_session.is_none() {
            self.ensure_bt_session()
                .await
                .map_err(|error| BtTaskOpError::Operation(error.to_string()))?;
        }
        let bt = self.bt_session.clone().ok_or_else(|| {
            BtTaskOpError::Operation("the BitTorrent session is not available".to_owned())
        })?;
        let running = self.runs.is_active(task_id);
        if let Some(handle) = bt.cached_handle(task_id).await {
            let in_error = matches!(handle.stats().state, librqbit::TorrentStatsState::Error);
            if running && !in_error && !handle.is_paused() {
                // 下载循环继续上报校验与之后的下载进度。
                bt.force_recheck(task_id).await?;
                log_info!("[manager] BT task {} rechecking while running", task_id);
                return Ok(());
            }
            if running {
                return Err(BtTaskOpError::StateConflict(
                    "the task is starting; try again in a moment".to_owned(),
                ));
            }
            if handle.is_paused() && !in_error {
                let handle = bt.force_recheck(task_id).await?;
                self.watch_offline_check(&bt, handle, task_id);
                log_info!("[manager] BT task {} rechecking while paused", task_id);
                return Ok(());
            }
            // 出错的句柄：摘掉后按下面的离线路径以暂停态重新加入并校验。
            bt.evict(task_id, false)
                .await
                .map_err(|error| BtTaskOpError::Operation(error.to_string()))?;
        } else if running {
            return Err(BtTaskOpError::StateConflict(
                "the torrent metadata is not known yet".to_owned(),
            ));
        }
        let source = self.bt_check_source(&task, &bt).await?;
        let only_files = (!selection.is_empty()).then(|| {
            selection
                .iter()
                .filter_map(|index| usize::try_from(*index).ok())
                .collect::<Vec<_>>()
        });
        let options = self.register_bt_download(&bt, &task).await;
        bt_downloader::recover_flat_completion(&self.db, task_id, &task.save_dir)
            .await
            .map_err(|error| BtTaskOpError::Operation(error.to_string()))?;
        let stage = bt_downloader::bt_stage_dir(&task.save_dir, task_id);
        if let Some(hash) = source.info_hash_hex() {
            let sidecar = bt.parts_sidecar_path(task_id);
            let dirs = (Path::new(&task.save_dir), stage.as_path());
            let wait = Some(super::snapshot::RENAME_LOCK_TIMEOUT);
            bt_downloader::restore_unfinished_completion(
                &self.db, task_id, dirs, sidecar, &hash, wait,
            )
            .await
            .map_err(|error| BtTaskOpError::StateConflict(error.to_string()))?;
        }
        let handle = bt
            .add_paused_for_check(
                task_id,
                &source,
                &stage,
                only_files,
                options.upload_limit_bps,
            )
            .await?;
        // 校验中的暂停任务也算 BT 活动：不让空闲回收把会话连同校验一起释放。
        self.bt_paused_idle_since = None;
        self.watch_offline_check(&bt, handle, task_id);
        log_info!("[manager] BT task {} rechecking offline", task_id);
        Ok(())
    }

    /// 离线校验优先用库里的种子。规则磁力复用恢复时的身份和路径校验；
    /// 普通磁力仍从会话目录读取 `{info_hash}.torrent`。
    async fn bt_check_source(
        &self,
        task: &TaskInfo,
        bt: &SharedBtSession,
    ) -> Result<TorrentSource, BtTaskOpError> {
        let not_known =
            || BtTaskOpError::StateConflict("the torrent metadata is not known yet".to_owned());
        if !is_magnet(&task.url) {
            let bytes = self
                .db
                .load_torrent_file_bytes(&task.task_id)
                .await?
                .filter(|bytes| !bytes.is_empty())
                .ok_or_else(not_known)?;
            return Ok(TorrentSource::TorrentFileBytes(bytes));
        }
        let source = super::bt_rules::admission(&self.db, &task.task_id)
            .await?
            .source(TorrentSource::Magnet(task.url.clone()));
        if matches!(source, TorrentSource::TorrentFileBytes(_)) {
            return Ok(source);
        }
        let expected = source.info_hash_hex().ok_or_else(not_known)?;
        let bytes = match tokio::fs::read(bt.torrent_path(&expected)).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(not_known());
            }
            Err(error) => {
                return Err(BtTaskOpError::Operation(format!(
                    "failed to read the cached torrent: {error}"
                )));
            }
        };
        let matches = librqbit::torrent_from_bytes(&bytes)
            .is_ok_and(|parsed| parsed.info_hash.as_string().eq_ignore_ascii_case(&expected));
        if !matches {
            return Err(not_known());
        }
        Ok(TorrentSource::TorrentFileBytes(bytes))
    }

    /// 等暂停态的校验结束，把校验出的进度落库并广播任务行（暂停的任务没有下载循环替它上报）。
    fn watch_offline_check(&self, bt: &Arc<SharedBtSession>, handle: BtHandle, task_id: &str) {
        let db = self.db.clone();
        let sink = self.sink.clone();
        let task_id = task_id.to_owned();
        bt.runtime_handle().spawn(async move {
            if let Err(error) = handle.wait_until_initialized().await {
                log_warn!(
                    "[BT] task={} recheck ended with an error: {error:#}",
                    task_id
                );
            }
            let stats = handle.stats();
            let checked = i64::try_from(stats.progress_bytes).unwrap_or(i64::MAX);
            if let Err(error) = db.update_task_progress(&task_id, checked).await {
                crate::logger::report_error("BT", "persist recheck progress", &error);
            }
            log_info!(
                "[BT] task={} recheck finished: {} / {} bytes",
                task_id,
                stats.progress_bytes,
                stats.total_bytes
            );
            bt_downloader::publish_bt_location(&db, sink.as_ref(), &task_id).await;
        });
    }

    /// 开始把 BT 任务的数据移动到 `save_dir`（`daemon.task.moveStorage`）。
    ///
    /// 为搬移暂停的下载记在 `edit_resumes` 里，搬完自动继续：期间用户暂停会撤销它，停机时写回
    /// 等待，下次启动继续。
    ///
    /// 下载中的任务先暂停，等下载循环退出（返回 `Wait`）；做种中的先停止做种。随后把任务摘出
    /// BT 会话、写下搬移日志，返回在 actor 之外执行的作业。目标与当前目录相同为 `Unchanged`。
    ///
    /// # Errors
    /// 任务不存在 / 不是 BT 任务（`NotFound`）；尚未开始、正在收尾 / 校验 / 搬移，或上一次搬移
    /// 到别处还没完成（`StateConflict`）；目标为空、不是绝对路径或落在任务自己的数据里面
    /// （`InvalidArgument`）；目标目录里已有同名条目（`Conflict`）；建目录 / 摘出会话失败
    /// （`Operation`）。
    pub async fn begin_bt_move(
        &mut self,
        task_id: &str,
        save_dir: &str,
    ) -> Result<BtMoveStart, BtTaskOpError> {
        let started = self
            .begin_bt_move_inner(task_id, save_dir, |to| {
                prepare_move_destination(
                    to,
                    #[cfg(not(windows))]
                    crate::bt_durability::sync_dir,
                )
            })
            .await;
        // 为这次搬移暂停的下载，搬移没开始就恢复原状。
        if matches!(started, Ok(BtMoveStart::Unchanged) | Err(_)) {
            self.abandon_bt_move(task_id).await;
        }
        started
    }

    /// 放弃等待中的搬移：为它暂停的下载恢复原状。搬移或改属性已在进行时不动。
    pub async fn abandon_bt_move(&mut self, task_id: &str) {
        if !self.bt_move_running(task_id) && self.edit_resumes.remove(task_id).is_some() {
            self.resume_interrupted_by_move(task_id).await;
            // 旧 writer 还在退出时，恢复请求转挂到它的结束回执上，仍要留在名单里。
            if !self.runs.is_resuming(task_id) {
                self.forget_startup_resume(task_id).await;
            }
            self.reconcile_priority().await;
        }
    }

    /// 恢复被搬移打断的下载。打断时恰好完成的按「完成后做种」的设置处理，不当作用户手动做种。
    async fn resume_interrupted_by_move(&mut self, task_id: &str) {
        match self.db.load_task_by_id(task_id).await {
            // 装箱：接回做种的失败路径会绕回搬移收尾。
            Ok(Some(task)) if task.status == 3 => {
                Box::pin(self.seed_after_reconnect(task_id)).await;
            }
            // 搬移期间点的继续同样用掉定时。
            Ok(_) => self.resume_task(task_id).await,
            Err(error) => {
                crate::logger::report_error("download-manager", "load moved task", &error);
            }
        }
    }

    /// 为搬移停下在途的下载，搬完再恢复。它仍算占着队列，Boost 也不因此结束。
    async fn interrupt_for_bt_move(&mut self, task_id: &str, queue_id: String) {
        self.pause_task_for_reconnect(task_id).await;
        self.runs.withdraw_resume(task_id);
        self.hold_resume(task_id, queue_id).await;
        self.drain_queue().await;
        self.sync_queue_occupancy();
    }

    async fn begin_bt_move_inner(
        &mut self,
        task_id: &str,
        save_dir: &str,
        prepare_destination: SyncDir,
    ) -> Result<BtMoveStart, BtTaskOpError> {
        let task = self.load_bt_task_for_op(task_id).await?;
        let to = bt_downloader::normalize_save_dir(save_dir);
        if to.is_empty() {
            return Err(BtTaskOpError::InvalidArgument(
                "the destination folder is empty".to_owned(),
            ));
        }
        if !Path::new(&to).is_absolute() {
            return Err(BtTaskOpError::InvalidArgument(
                "the destination folder must be an absolute path".to_owned(),
            ));
        }
        if self
            .db
            .get_config(&crate::task_edit::storage::MovePlan::journal_key(task_id))
            .await?
            .is_some()
        {
            return Err(BtTaskOpError::StateConflict(
                "a previous Properties relocation has not finished".to_owned(),
            ));
        }
        // 启动清理正在删它的暂存目录：搬移会带上这个目录，等它删完。
        if !self.stage_gate.reserve(task_id) {
            return Ok(BtMoveStart::Wait);
        }
        let key = bt_move::journal_key(task_id);
        if let Some(journal) = self
            .db
            .get_config(&key)
            .await?
            .and_then(|text| MoveJournal::parse(&text))
        {
            // 上一次搬移没做完（数据分散在两处）：只能接着搬到原定的目标。
            if bt_downloader::save_dirs_differ(&journal.to, &to).await {
                return Err(BtTaskOpError::StateConflict(format!(
                    "a previous move to '{}' has not finished; move the task there first",
                    journal.to
                )));
            }
            let guard = self.begin_move_guard(task_id)?;
            if reseeds_after_interruption(&journal, &task) {
                self.mark_moving_seeder(task_id).await?;
            }
            log_info!(
                "[manager] BT task {} finishing an interrupted move to {}",
                task_id,
                journal.to
            );
            return Ok(BtMoveStart::Started(move_job(
                self.db.clone(),
                task_id.to_owned(),
                journal,
                guard,
                true,
            )));
        }
        if !bt_downloader::save_dirs_differ(&task.save_dir, &to).await {
            return Ok(BtMoveStart::Unchanged);
        }
        let queued = self.queue.pending.iter().any(|q| q.task_id == task_id);
        // 旧会话还占着文件，重建收尾也会按当前位置挂载做种：等它结束。
        if self.bt_rebuild.is_some() {
            // 先撤下排队与挂着的恢复，否则重建收尾会在搬移前启动它。
            if queued || self.runs.is_resuming(task_id) {
                self.interrupt_for_bt_move(task_id, task.queue_id).await;
            }
            return Ok(BtMoveStart::Wait);
        }
        // 完成状态等待补写。
        if self.uncommitted.contains_key(task_id) {
            return Ok(BtMoveStart::Wait);
        }
        if !matches!(task.status, 1..=4) {
            return Err(BtTaskOpError::StateConflict(
                "the download has not started yet".to_owned(),
            ));
        }
        // 刚完成、正在后台清理 staging：稍后再试。
        if self
            .after_commits
            .get(task_id)
            .is_some_and(|done| !done.is_cancelled())
        {
            return Ok(BtMoveStart::Wait);
        }
        if let Some(bt) = &self.bt_session
            && (bt.is_finishing(task_id) || bt.is_reseeding(task_id))
        {
            return Err(BtTaskOpError::StateConflict(
                "the task is busy finishing or checking its data".to_owned(),
            ));
        }
        if self.integrity_checks.is_running(task_id) || self.file_hash_jobs.is_running(task_id) {
            return Err(BtTaskOpError::StateConflict(
                "a check of the task's files is running".to_owned(),
            ));
        }
        // 目标检查在暂停之前：被拒的搬移不打断下载。
        let from = PathBuf::from(&task.save_dir);
        let to_path = PathBuf::from(&to);
        let (names, _) = self.bt_move_names(&task, false).await?;
        check_linked_sources(&self.db, &from, &names).await?;
        self.check_bt_move_target(&from, &to_path, &names).await?;
        // 下载中 / 排队中：先静默暂停，等下载循环退出（它的 TaskDone 结束暂停流程）。
        if self.runs.is_active(task_id) || queued {
            self.interrupt_for_bt_move(task_id, task.queue_id).await;
            return Ok(BtMoveStart::Wait);
        }
        if self.runs.is_stopping(task_id) {
            return Ok(BtMoveStart::Wait);
        }

        // 下载循环已退出：此刻的条目才是最终要搬的，再查一遍后建目标目录。
        let (names, track_flat) = self.bt_move_names(&task, true).await?;
        check_linked_sources(&self.db, &from, &names).await?;
        self.check_bt_move_target(&from, &to_path, &names).await?;
        tokio::task::spawn_blocking(move || {
            #[cfg(windows)]
            if !track_flat {
                // The legacy mover does not use NTFS flat-publication
                // receipts. Keep ordinary folder creation on its path.
                return std::fs::create_dir_all(&to_path);
            }
            prepare_destination(&to_path)
        })
        .await
        .map_err(|error| {
            BtTaskOpError::Operation(format!("cannot prepare destination folder '{to}': {error}"))
        })?
        .map_err(|error| {
            BtTaskOpError::Operation(format!("cannot prepare destination folder '{to}': {error}"))
        })?;

        let guard = self.begin_move_guard(task_id)?;
        let reseed = task.status == 3
            && (task.seeding_status == SEEDING_STATUS_ACTIVE
                || task.seeding_status == SEEDING_STATUS_QUEUED);
        let journal = MoveJournal {
            from: task.save_dir.clone(),
            to,
            names,
            reseed,
            track_flat: Some(track_flat),
        };
        // The worker may durably move data out of the recorded location.
        // 先写日志再停做种：库写不进时做种照旧。报错的写入可能已落库，撤下它。
        if let Err(error) = self.db.set_config_durable(&key, &journal.encode()).await {
            self.drop_move_journal(&key).await;
            return Err(error.into());
        }
        if let Some(bt) = self.bt_session.clone() {
            // 先摘出会话（失败时做种照旧），再注销做种者。
            if let Err(error) = bt.evict(task_id, true).await {
                self.drop_move_journal(&key).await;
                return Err(BtTaskOpError::Operation(error.to_string()));
            }
            if reseed {
                if let Some(seed) = bt.unregister_seeder(task_id).await
                    && let Err(error) = self
                        .db
                        .settle_seeding(task_id, seed.seed_time_secs, seed.unpersisted_upload)
                        .await
                {
                    crate::logger::report_error("download-manager", "persist seeding time", &error);
                }
                // 让出的做种槽位立即给排队中的下一个。
                self.reconcile_seeding_slots().await;
            }
        }
        // 只影响显示：搬完时「做种中」与「排队做种」都会接回。
        if reseed && let Err(error) = self.mark_moving_seeder(task_id).await {
            crate::logger::report_error("download-manager", "persist task state", &error);
        }
        log_info!(
            "[manager] BT task {} moving {:?} from {} to {}",
            task_id,
            journal.names,
            journal.from,
            journal.to
        );
        Ok(BtMoveStart::Started(move_job(
            self.db.clone(),
            task_id.to_owned(),
            journal,
            guard,
            false,
        )))
    }

    /// 搬移期间显示为排队做种；搬完仍是这个状态就接回做种。
    pub(super) async fn mark_moving_seeder(
        &mut self,
        task_id: &str,
    ) -> Result<(), crate::error::DbError> {
        self.db
            .update_task_seeding_status(task_id, SEEDING_STATUS_QUEUED, MOVING_MESSAGE)
            .await?;
        self.emit_progress_from_db(task_id, 3, SEEDING_STATUS_QUEUED, MOVING_MESSAGE, 0)
            .await;
        Ok(())
    }

    async fn check_bt_move_target(
        &self,
        from: &Path,
        to: &Path,
        names: &[String],
    ) -> Result<(), BtTaskOpError> {
        let (from, to, names) = (from.to_path_buf(), to.to_path_buf(), names.to_vec());
        tokio::task::spawn_blocking(move || check_move_target(&from, &to, &names))
            .await
            .map_err(|error| {
                BtTaskOpError::Operation(format!("destination check failed: {error}"))
            })?
    }

    fn begin_move_guard(&self, task_id: &str) -> Result<TaskJobGuard, BtTaskOpError> {
        self.bt_moves.begin(task_id).ok_or_else(|| {
            BtTaskOpError::StateConflict("the task's data is already being moved".to_owned())
        })
    }

    /// 保存目录下属于任务、需要随任务搬走的顶层条目：未完成任务的 staging 目录与完成收尾
    /// 中途已落下的顶层名，已完成任务的落盘名与登记的其余产物（以及残留的 staging）。
    pub(super) async fn bt_move_names(
        &self,
        task: &TaskInfo,
        settled: bool,
    ) -> Result<(Vec<String>, bool), BtTaskOpError> {
        let stage_name = format!("{}{}", bt_downloader::BT_STAGE_PREFIX, task.task_id);
        let mut names = vec![stage_name];
        let flat = bt_downloader::FlatCompletionPaths::load(&self.db, &task.task_id).await?;
        if flat
            .as_ref()
            .is_some_and(bt_downloader::FlatCompletionPaths::deletion_pending)
        {
            return Err(BtTaskOpError::StateConflict(
                "finish the interrupted file deletion before changing the save directory"
                    .to_owned(),
            ));
        }
        let flat_paths = if task.status == 3 {
            names.push(task.file_name.clone());
            names.extend(self.db.load_task_artifacts(&task.task_id).await?);
            None
        } else {
            if flat
                .as_ref()
                .is_some_and(bt_downloader::FlatCompletionPaths::relocation_pending)
            {
                return Err(BtTaskOpError::StateConflict(
                    "finish the interrupted flat move before changing the save directory"
                        .to_owned(),
                ));
            }
            if flat.is_none()
                && let Some(top) = self
                    .db
                    .get_config(&format!("bt_completion_top_{}", task.task_id))
                    .await?
            {
                names.push(top);
            }
            flat
        };
        let from = PathBuf::from(&task.save_dir);
        let stage = from.join(&names[0]);
        let flat_paths = match flat_paths {
            Some(paths) if settled => Some(
                paths
                    .recover(&self.db, &task.task_id, from.clone(), stage.clone())
                    .await
                    .map_err(|error| BtTaskOpError::Operation(error.to_string()))?,
            ),
            paths => paths,
        };
        tokio::task::spawn_blocking(move || {
            let track_flat = flat_paths.is_some();
            if let Some(mut paths) = flat_paths {
                if !settled {
                    paths.reconcile(&from, &stage)?;
                }
                names.extend(paths.moved_names(&from)?);
            }
            let mut seen = std::collections::HashSet::new();
            names.retain(|name| {
                is_safe_file_name(name)
                    && seen.insert(name.clone())
                    && std::fs::symlink_metadata(from.join(name)).is_ok()
            });
            Ok::<_, std::io::Error>((names, track_flat))
        })
        .await
        .map_err(|error| BtTaskOpError::Operation(format!("listing task data failed: {error}")))?
        .map_err(|error| BtTaskOpError::Operation(format!("checking task data failed: {error}")))
    }

    /// 把搬移作业的结果落库，并恢复任务原来的运行状态：成功则在新位置，失败（已回滚）则在
    /// 旧位置。数据分散在两处（回滚也失败）时任务标为出错，日志保留到下次启动接着搬。
    ///
    /// # Errors
    /// 搬移失败（`Operation`），或新位置落库失败（`Operation`，日志保留，下次启动补齐）。
    pub async fn finish_bt_move(&mut self, outcome: BtMoveOutcome) -> Result<(), BtTaskOpError> {
        let task_id = outcome.task_id.clone();
        let result = self.settle_bt_move(outcome).await;
        // 落库失败时不恢复下载：登记留着会让 Boost 与队列一直等它。
        self.edit_resumes.remove(&task_id);
        self.forget_startup_resume(&task_id).await;
        self.reconcile_priority().await;
        self.sync_queue_occupancy();
        result
    }

    async fn settle_bt_move(&mut self, outcome: BtMoveOutcome) -> Result<(), BtTaskOpError> {
        let BtMoveOutcome {
            task_id,
            journal,
            result,
            guard,
        } = outcome;
        // 停机打断：日志还在，下次启动续搬，不能记成搬移失败。
        if guard.token().is_cancelled()
            && let Err(MoveError::Split(message)) = result
        {
            return Err(BtTaskOpError::Operation(message));
        }
        let key = bt_move::journal_key(&task_id);
        let Some(task) = self.db.load_task_by_id(&task_id).await? else {
            if let Err(error) = self.db.delete_config(&key).await {
                crate::logger::report_warning("download-manager", "drop move journal", &error);
            }
            return Ok(());
        };
        let (result, restore) = match result {
            Ok((moved, _paths)) => {
                if let Err(error) = commit_move_journal(&self.db, &task_id, &journal, true).await {
                    drop(guard);
                    return Err(BtTaskOpError::Operation(format!(
                        "the data was moved but the new location could not be saved ({error:#}); it is saved on the next start"
                    )));
                }
                log_info!(
                    "[manager] BT task {} moved {} item(s) to {}",
                    task_id,
                    moved,
                    journal.to
                );
                (Ok(()), true)
            }
            Err(MoveError::RolledBack(message)) => {
                log_warn!(
                    "[manager] BT task {} move rolled back: {}",
                    task_id,
                    message
                );
                commit_move_journal(&self.db, &task_id, &journal, false).await?;
                (Err(BtTaskOpError::Operation(message)), true)
            }
            Err(MoveError::Conflict(name)) => {
                commit_move_journal(&self.db, &task_id, &journal, false).await?;
                (
                    Err(BtTaskOpError::Conflict(format!(
                        "'{name}' already exists in the destination folder"
                    ))),
                    true,
                )
            }
            Err(MoveError::Split(message)) => {
                crate::log_error!(
                    "[manager] BT task {} move left data split: {}",
                    task_id,
                    message
                );
                // 下面的失败原因会盖掉搬移期间用户对做种的停止或恢复，先记进日志，续搬时照它办。
                let reseed = super::bt_rebuild::wants_seeding(&task);
                if journal.reseed != reseed {
                    let latest = MoveJournal {
                        reseed,
                        ..journal.clone()
                    };
                    if let Err(error) = self.db.set_config_durable(&key, &latest.encode()).await {
                        crate::logger::report_error(
                            "download-manager",
                            "save move journal",
                            &error,
                        );
                    }
                }
                let marked = if task.status == 3 {
                    self.db
                        .update_task_seeding_status(
                            &task_id,
                            SeedingStopReason::UserStopped.as_i32(),
                            &message,
                        )
                        .await
                } else {
                    self.db.update_task_status(&task_id, 4, &message).await
                };
                if let Err(error) = marked {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                }
                (Err(BtTaskOpError::Operation(message)), false)
            }
        };
        drop(guard);
        bt_downloader::publish_bt_location(&self.db, self.sink.as_ref(), &task_id).await;
        let resume_after = self.edit_resumes.remove(&task_id).is_some();
        if restore {
            // 搬移期间用户可能停止或恢复了做种：以库为准。
            let reseed = super::bt_rebuild::wants_seeding(&task);
            self.restore_after_move(&task_id, reseed, resume_after)
                .await;
            if journal.reseed && !reseed {
                self.settle_stopped_seeder(&task_id).await;
            }
        }
        result
    }

    /// 搬移或改属性期间停止的做种，结束后才能按保留期清理。
    pub(super) async fn settle_stopped_seeder(&mut self, task_id: &str) {
        self.hold_retention_grace([task_id]);
        self.purge_after_seeding_stopped().await;
    }

    async fn drop_move_journal(&self, key: &str) {
        if let Err(error) = self.db.delete_config(key).await {
            crate::logger::report_warning("download-manager", "drop move journal", &error);
        }
    }

    /// 搬移结束后回到原状态：做种中的重新挂载做种，下载中的继续下载。
    pub(super) async fn restore_after_move(
        &mut self,
        task_id: &str,
        reseed: bool,
        resume_after: bool,
    ) {
        if reseed {
            let mut task = match self.db.load_task_by_id(task_id).await {
                Ok(Some(task)) => task,
                Ok(None) => return,
                Err(error) => {
                    crate::logger::report_error("download-manager", "reload moved task", &error);
                    return;
                }
            };
            if self.defer_seeding_to_rebuild(task_id).await {
                return;
            }
            // 挂载失败时回落到「已停止」并附原因，而不是停在「移动中」。
            let stopped = SeedingStopReason::UserStopped;
            task.seeding_status = stopped.as_i32();
            task.seeding_message = stopped.message().to_owned();
            if self.bt_session.is_none()
                && let Err(error) = self.ensure_bt_session().await
            {
                log_warn!(
                    "[manager] BT task {} cannot seed after the move: {}",
                    task_id,
                    error
                );
                if let Err(error) = self
                    .db
                    .update_task_seeding_status(task_id, stopped.as_i32(), stopped.message())
                    .await
                {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                }
                self.emit_progress_from_db(task_id, 3, stopped.as_i32(), stopped.message(), 0)
                    .await;
                // 停止原因已落库：进宽限后清理，立即模式不必等下一次完成或重扫。
                self.hold_retention_grace([task_id]);
                self.purge_after_seeding_stopped().await;
                return;
            }
            if let Some(bt) = self.bt_session.clone()
                && matches!(
                    self.spawn_reseed_from_disk(bt, &task).await,
                    ReseedStart::DecidedStop
                )
            {
                // 没有种子字节，不再做种：同样进宽限后清理。
                self.hold_retention_grace([task_id]);
                self.purge_after_seeding_stopped().await;
            }
        } else if resume_after {
            self.resume_interrupted_by_move(task_id).await;
        }
    }

    /// 启动时把上次中断的 BT 数据搬移做完（见 [`crate::bt_move`]），须在扫描 staging 与续种
    /// 之前调用。做不完的保留日志，任务标为出错；[`STARTUP_MOVE_WAIT`] 内没搬完的转到后台，
    /// 结果经 [`Self::finish_startup_move`] 收尾，期间任务按「搬移中」处理。
    pub(super) async fn recover_bt_moves(&self) {
        self.recover_bt_moves_within(STARTUP_MOVE_WAIT).await;
    }

    pub(super) async fn recover_bt_moves_within(&self, wait: std::time::Duration) {
        let deadline = tokio::time::Instant::now() + wait;
        let journals = match self
            .db
            .list_config_with_prefix(bt_move::JOURNAL_PREFIX)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                crate::logger::report_warning("download-manager", "load move journals", &error);
                return;
            }
        };
        for (key, text) in journals {
            let Some(task_id) = key.strip_prefix(bt_move::JOURNAL_PREFIX) else {
                continue;
            };
            let task = match self.db.load_task_by_id(task_id).await {
                Ok(Some(task)) => task,
                Ok(None) => {
                    self.drop_move_journal(&key).await;
                    continue;
                }
                Err(error) => {
                    crate::logger::report_warning("download-manager", "load moved task", &error);
                    continue;
                }
            };
            let Some(journal) = MoveJournal::parse(&text) else {
                self.drop_move_journal(&key).await;
                continue;
            };
            let Some(guard) = self.bt_moves.begin(task_id) else {
                continue;
            };
            let mut job = move_job(
                self.db.clone(),
                task_id.to_owned(),
                journal.clone(),
                guard,
                true,
            );
            let Ok(outcome) = tokio::time::timeout_at(deadline, &mut job).await else {
                self.continue_move_in_background(&task, &journal, job).await;
                continue;
            };
            // 登记占到新位置落库为止。
            let BtMoveOutcome {
                result,
                guard: _guard,
                ..
            } = outcome;
            match result {
                Ok((moved, _paths)) => {
                    if let Err(error) = commit_move_journal(&self.db, task_id, &journal, true).await
                    {
                        crate::logger::report_error("download-manager", "save moved task", &error);
                        continue;
                    }
                    // 写回排队做种，由随后的自动续种接回，旧的失败原因一并清掉。
                    if reseeds_after_interruption(&journal, &task)
                        && let Err(error) = self.db.set_task_seeding_queued(task_id).await
                    {
                        crate::logger::report_error(
                            "download-manager",
                            "persist seeding state",
                            &error,
                        );
                    }
                    log_info!(
                        "[manager] startup: finished moving BT task {} to {} ({} item(s))",
                        task_id,
                        journal.to,
                        moved
                    );
                }
                Err(error) => {
                    let message = format!(
                        "moving the data to '{}' did not finish: {error}",
                        journal.to
                    );
                    log_warn!("[manager] startup: BT task {} {}", task_id, message);
                    if task.status != 3
                        && let Err(error) = self.db.update_task_status(task_id, 4, &message).await
                    {
                        crate::logger::report_error(
                            "download-manager",
                            "persist task state",
                            &error,
                        );
                    }
                }
            }
        }
        recover_move_marker_cleanups(&self.db).await;
        #[cfg(windows)]
        bt_downloader::recover_flat_output_cleanups(&self.db).await;
    }

    async fn continue_move_in_background(
        &self,
        task: &TaskInfo,
        journal: &MoveJournal,
        job: BtMoveJob,
    ) {
        log_info!(
            "[manager] startup: BT task {} keeps moving to {} in the background",
            task.task_id,
            journal.to
        );
        // 先派出去再写库：作业可能正占着数据库连接，不推进它会互相等。
        let settled = self.startup_move_tx.clone();
        tokio::spawn(async move {
            if settled.send(job.await).is_err() {
                tracing::debug!("startup move receiver closed; its journal is kept");
            }
        });
        // 写回排队：自动续种见日志未清会保持排队，搬完再接回。
        if reseeds_after_interruption(journal, task)
            && let Err(error) = self.db.set_task_seeding_queued(&task.task_id).await
        {
            crate::logger::report_error("download-manager", "persist seeding state", &error);
        }
    }

    pub(crate) fn take_startup_move_rx(
        &mut self,
    ) -> Option<tokio::sync::mpsc::UnboundedReceiver<BtMoveOutcome>> {
        self.startup_move_rx.take()
    }

    pub(crate) async fn finish_startup_move(&mut self, outcome: BtMoveOutcome) {
        if let Err(error) = self.finish_bt_move(outcome).await {
            crate::logger::report_warning("download-manager", "finish interrupted move", &error);
        }
    }
}

/// 续完中断的搬移后是否接回做种：搬移失败时标成了停止并附失败原因，用户自己停止的不接回。
fn reseeds_after_interruption(journal: &MoveJournal, task: &TaskInfo) -> bool {
    journal.reseed
        && task.status == 3
        && task.seeding_message != SeedingStopReason::UserStopped.message()
}

/// librqbit 的重命名表：落库表的下标与 `/` 分隔路径转成 `usize` 与 `PathBuf`。
pub(super) fn session_renames(
    table: &std::collections::BTreeMap<u32, String>,
) -> std::collections::BTreeMap<usize, PathBuf> {
    table
        .iter()
        .filter_map(|(index, path)| Some((usize::try_from(*index).ok()?, PathBuf::from(path))))
        .collect()
}

fn move_job(
    db: Db,
    task_id: String,
    journal: MoveJournal,
    guard: TaskJobGuard,
    resume: bool,
) -> BtMoveJob {
    Box::pin(async move {
        let guard = Arc::new(guard);
        let result = execute_move(&db, &task_id, &journal, resume, Some(Arc::clone(&guard))).await;
        BtMoveOutcome {
            task_id,
            journal,
            result,
            guard,
        }
    })
}

async fn commit_move_journal(
    db: &Db,
    task_id: &str,
    journal: &MoveJournal,
    moved: bool,
) -> Result<(), BtTaskOpError> {
    let key = bt_move::journal_key(task_id);
    let new_save_dir = moved.then_some(journal.to.as_str());
    if journal.track_flat != Some(false)
        && let Some(mut flat) = bt_downloader::FlatCompletionPaths::load(db, task_id).await?
        && let Some((token, directories)) = flat.take_move_batch()
    {
        let cleanup_key = format!("{MOVE_CLEANUP_PREFIX}{}", uuid::Uuid::from_bytes(token));
        let cleanup = MoveMarkerCleanup {
            token,
            from: journal.from.as_str().into(),
            to: journal.to.as_str().into(),
            directories: directories.map(Some),
            removed: [false; 2],
        };
        let flat_json = flat
            .encode()
            .map_err(|error| BtTaskOpError::Operation(error.to_string()))?;
        let cleanup_json = serde_json::to_string(&cleanup)
            .map_err(|error| BtTaskOpError::Operation(error.to_string()))?;
        // The location, removal of active proof and registration for cleanup
        // must commit together. Cleanup can then stop between removals without
        // making a subsequent startup re-verify the completed move.
        db.commit_bt_move_journal(
            task_id,
            new_save_dir,
            &key,
            &[
                (
                    &bt_downloader::FlatCompletionPaths::config_key(task_id),
                    &flat_json,
                ),
                (&cleanup_key, &cleanup_json),
            ],
        )
        .await?;
        clean_move_markers(db, &cleanup_key, cleanup).await;
    } else {
        db.commit_bt_move_journal(task_id, new_save_dir, &key, &[])
            .await?;
    }
    Ok(())
}

async fn clean_move_markers(db: &Db, key: &str, cleanup: MoveMarkerCleanup<'_>) {
    let mut cleanup = MoveMarkerCleanup {
        from: cleanup.from.into_owned().into(),
        to: cleanup.to.into_owned().into(),
        token: cleanup.token,
        directories: cleanup.directories,
        removed: cleanup.removed,
    };
    let db_handle = db.clone();
    let cleanup_key = key.to_owned();
    let runtime = tokio::runtime::Handle::current();
    match tokio::task::spawn_blocking(move || {
        cleanup.clean(|cleanup, durable| {
            let text = serde_json::to_string(cleanup).map_err(std::io::Error::other)?;
            runtime
                .block_on(async {
                    if durable {
                        db_handle.set_config_durable(&cleanup_key, &text).await
                    } else {
                        db_handle.set_config(&cleanup_key, &text).await
                    }
                })
                .map_err(std::io::Error::other)
        })
    })
    .await
    {
        Ok(Ok(())) => {
            if let Err(error) = db.delete_config(key).await {
                crate::logger::report_warning(
                    "download-manager",
                    "drop move marker cleanup",
                    &error,
                );
            }
        }
        Ok(Err(error)) => {
            crate::logger::report_warning("download-manager", "clean move markers", &error);
        }
        Err(error) => {
            crate::logger::report_warning("download-manager", "join move marker cleanup", &error);
        }
    }
}

async fn recover_move_marker_cleanups(db: &Db) {
    match db.list_config_with_prefix(MOVE_CLEANUP_PREFIX).await {
        Ok(cleanups) => {
            for (key, text) in cleanups {
                match serde_json::from_str(&text) {
                    Ok(cleanup) => clean_move_markers(db, &key, cleanup).await,
                    Err(error) => crate::logger::report_warning(
                        "download-manager",
                        "read move marker cleanup",
                        &error,
                    ),
                }
            }
        }
        Err(error) => {
            crate::logger::report_warning("download-manager", "load move marker cleanups", &error);
        }
    }
}

async fn execute_move(
    db: &Db,
    task_id: &str,
    journal: &MoveJournal,
    resume: bool,
    job: Option<Arc<TaskJobGuard>>,
) -> Result<(usize, Vec<Arc<Path>>), MoveError> {
    let flat = if journal.track_flat != Some(false) || journal.names.is_empty() {
        bt_downloader::FlatCompletionPaths::load(db, task_id)
            .await
            .map_err(|error| MoveError::Split(format!("load flat completion identity: {error}")))?
    } else {
        None
    };
    if journal.track_flat == Some(true) && flat.is_none() {
        return Err(MoveError::Split(
            "the flat move's file ownership journal is missing".to_owned(),
        ));
    }
    if journal.names.is_empty() {
        if flat
            .as_ref()
            .is_none_or(|paths| !paths.relocation_pending())
        {
            return Ok((0, Vec::new()));
        }
        if journal.track_flat == Some(false) {
            return Err(MoveError::Split(
                "an interrupted flat relocation is not covered by this move journal".to_owned(),
            ));
        }
    }
    let legacy_without_ownership = journal.track_flat.is_none() && flat.is_none();
    let from = PathBuf::from(&journal.from);
    let to = PathBuf::from(&journal.to);
    let paths = acquire_move_paths(db, &from, &to, &journal.names, resume)
        .await
        .map_err(|message| {
            if resume {
                MoveError::Split(message)
            } else {
                MoveError::RolledBack(message)
            }
        })?;
    let stage = bt_downloader::bt_stage_dir(&journal.from, task_id);
    let names = journal.names.clone();
    let db = db.clone();
    let task_id = task_id.to_owned();
    let runtime = tokio::runtime::Handle::current();
    let cancel = job.as_ref().map(|job| job.token()).unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        // The disk worker can outlive the awaiting future. Keep the task guard
        // here, and return the path leases to guard the durable location commit.
        let _job = job;
        let directories = bt_downloader::FlatMoveDirs::read(&from, &to)
            .map_err(|error| MoveError::Split(format!("check storage directories: {error}")))?;
        let save = |paths: &bt_downloader::FlatCompletionPaths| {
            // Every publish and removal is preceded by a save. After a stop the
            // next process owns the journal, so this one must not advance it.
            if cancel.is_cancelled() {
                return Err(std::io::Error::other("the move was stopped"));
            }
            runtime
                .block_on(paths.save_durable(&db, &task_id))
                .map_err(std::io::Error::other)
        };
        let mut flat = flat;
        let moved = bt_move::move_entries_with_flat_journal(
            &from,
            &to,
            &names,
            resume,
            legacy_without_ownership.then_some(stage.as_path()),
            flat.as_mut().map(|paths| bt_move::FlatMove {
                paths,
                stage: &stage,
                save: &save,
                #[cfg(test)]
                force_copy: false,
            }),
            &cancel,
        )?;
        if flat.is_some()
            && bt_downloader::FlatMoveDirs::read(&from, &to)
                .map_err(|error| MoveError::Split(format!("check storage directories: {error}")))?
                != directories
        {
            return Err(MoveError::Split(
                "the storage directories changed during the flat move".to_owned(),
            ));
        }
        Ok((moved, paths))
    })
    .await
    .map_err(|error| MoveError::Split(format!("move worker failed: {error}")))?
}

async fn acquire_move_paths(
    db: &Db,
    from: &Path,
    to: &Path,
    names: &[String],
    resume: bool,
) -> Result<Vec<Arc<Path>>, String> {
    // Lease both endpoints atomically against reuse and other mutators.
    // Unrelated paths can still publish during the disk move.
    let _publication = db
        .lock_bt_publication()
        .await
        .map_err(|error| format!("cannot check BT move aliases: {error}"))?;
    let links = db
        .reused_file_paths()
        .await
        .map_err(|error| format!("cannot check BT move references: {error:#}"))?;
    let paths: Vec<_> = if names.is_empty() {
        // Older journals can omit the name of a pending flat relocation.
        vec![from.to_owned(), to.to_owned()]
    } else {
        [from, to]
            .into_iter()
            .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
            .collect()
    };
    crate::publication::ensure_no_path_edits(db, paths.iter().map(PathBuf::as_path)).await?;
    for path in &paths {
        if db.is_bt_move_path(path).await || db.intermediate_outputs.overlaps(path).await {
            return Err(format!("file operations are busy at {}", path.display()));
        }
        #[cfg(feature = "plugins")]
        if db.completion_hook_outputs.overlaps(path).await {
            return Err(format!("file operations are busy at {}", path.display()));
        }
        if linked_path_in(&links, path, &[]).await {
            return Err(linked_move_message(path));
        }
    }
    // 续搬时文件可能已分散在两处，拒绝会锁住任务；日志在，也不会再有新的认领。
    if !resume && let Some(path) = skipped_source(db, from, names).await? {
        return Err(linked_move_message(&path));
    }
    Ok(db.moving_outputs.protect_many(paths))
}

/// `from` 下要搬的条目里，仍被别的任务按「跳过」认领着的文件。文件已不在的认领不算。
async fn skipped_source(db: &Db, from: &Path, names: &[String]) -> Result<Option<PathBuf>, String> {
    let adopted = db
        .skipped_file_paths()
        .await
        .map_err(|error| format!("cannot check BT move references: {error:#}"))?;
    if adopted.is_empty() {
        return Ok(None);
    }
    let from = from.to_owned();
    let names = names.to_vec();
    tokio::task::spawn_blocking(move || {
        let root = std::fs::canonicalize(&from).ok()?;
        let entries: HashSet<PathBuf> = names
            .iter()
            .filter_map(|name| std::fs::canonicalize(from.join(name)).ok())
            .collect();
        // 每个目录只解析一次：认领记录可能很多，也可能在别的慢盘上。
        let mut inside: HashMap<&str, bool> = HashMap::new();
        adopted.iter().find_map(|(dir, name)| {
            let near = *inside.entry(dir).or_insert_with(|| {
                std::fs::canonicalize(dir).is_ok_and(|dir| dir.starts_with(&root))
            });
            if !near {
                return None;
            }
            let path = crate::path_guard::task_target_path(dir, name)?;
            let resolved = std::fs::canonicalize(&path).ok()?;
            resolved
                .ancestors()
                .any(|entry| entries.contains(entry))
                .then_some(path)
        })
    })
    .await
    .map_err(|error| format!("cannot check BT move references: {error}"))
}

async fn check_linked_sources(db: &Db, from: &Path, names: &[String]) -> Result<(), BtTaskOpError> {
    let links = db.reused_file_paths().await?;
    if !links.is_empty() {
        for name in names {
            let path = from.join(name);
            if linked_path_in(&links, &path, &[]).await {
                return Err(BtTaskOpError::StateConflict(linked_move_message(&path)));
            }
        }
    }
    Ok(())
}

fn linked_move_message(path: &Path) -> String {
    format!("a completed download references {}", path.display())
}

/// 目标目录不能落在要搬的条目里面（按规范化路径比较，挡住符号链接 / 大小写别名），也不能是
/// 当前目录的另一种写法；已存在时不能已有同名条目。目标不必存在。阻塞调用。
fn check_move_target(from: &Path, to: &Path, names: &[String]) -> Result<(), BtTaskOpError> {
    let target = canonicalize_lenient(to).map_err(|error| {
        BtTaskOpError::Operation(format!(
            "cannot resolve the destination folder '{}': {error}",
            to.display()
        ))
    })?;
    if std::fs::canonicalize(from).is_ok_and(|source| source == target) {
        // 换了一种写法的同一个目录：条目都在原处，按冲突报出，不做任何改动。
        return Err(BtTaskOpError::Conflict(
            "the destination is the task's current folder".to_owned(),
        ));
    }
    for name in names {
        if let Ok(entry) = std::fs::canonicalize(from.join(name))
            && target.starts_with(&entry)
        {
            return Err(BtTaskOpError::InvalidArgument(format!(
                "the destination is inside the task's own data ('{name}')"
            )));
        }
    }
    if let Some(name) = bt_move::find_conflict(to, names) {
        return Err(BtTaskOpError::Conflict(format!(
            "'{name}' already exists in '{}'",
            to.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resumed_bt_move_preserves_reused_file_and_its_journal() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        let name = "tree";
        std::fs::create_dir_all(from.join(name)).unwrap();
        std::fs::create_dir(&to).unwrap();
        let file = from.join(name).join("content.bin");
        std::fs::write(&file, b"already reused").unwrap();

        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        db.insert_task(
            "reuse",
            "https://example.com/content.bin",
            "content.bin",
            file.parent().unwrap().to_str().unwrap(),
            1,
            14,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            3,
        )
        .await
        .unwrap();
        db.set_exists_decision("reuse", crate::file_exists::ExistsDecision::Reuse.as_db())
            .await
            .unwrap();
        let journal = MoveJournal {
            from: from.to_str().unwrap().into(),
            to: to.to_str().unwrap().into(),
            names: vec![name.into()],
            reseed: false,
            track_flat: Some(false),
        };
        let key = bt_move::journal_key("moving");
        db.set_config(&key, &journal.encode()).await.unwrap();

        assert!(matches!(
            execute_move(&db, "moving", &journal, true, None).await,
            Err(MoveError::Split(message)) if message.contains("completed download references")
        ));
        assert_eq!(std::fs::read(&file).unwrap(), b"already reused");
        assert!(!to.join(name).exists());
        assert_eq!(db.get_config(&key).await.unwrap(), Some(journal.encode()));
    }

    #[cfg(feature = "plugins")]
    #[tokio::test]
    async fn bt_move_rejects_hook_writers_on_either_endpoint() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        std::fs::create_dir_all(from.join("tree")).unwrap();
        std::fs::create_dir(&to).unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let names = ["tree".into()];
        // A source subtree and a destination ancestor both overlap the move.
        // The destination leaf need not exist for the check to block it.
        for hook_path in [from.join("tree/working"), to.clone()] {
            let hook = {
                let _publication = db.lock_reuse_publication().await;
                db.completion_hook_outputs.protect(hook_path)
            };
            assert!(matches!(
                acquire_move_paths(&db, &from, &to, &names, false).await,
                Err(error) if error.contains("file operations are busy")
            ));
            let other = root.path().join("other");
            let unrelated =
                acquire_move_paths(&db, &from, &other, &["sibling".into()], false).await;
            assert!(unrelated.is_ok(), "an unrelated move must not be blocked");
            drop(hook);
            assert!(
                acquire_move_paths(&db, &from, &to, &names, false)
                    .await
                    .is_ok()
            );
        }
    }

    /// 只有按「跳过」认领、且文件还在的任务挡住首次搬移；普通同名旧记录和续搬都放行。
    #[tokio::test]
    async fn bt_move_refuses_only_files_adopted_by_a_skip() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        std::fs::create_dir_all(from.join("tree")).unwrap();
        std::fs::create_dir(&to).unwrap();
        std::fs::write(from.join("tree/a.bin"), b"payload").unwrap();
        for (decision, status, name, resume, refused) in [
            ("skip", 3, "a.bin", false, true),
            ("skip", 5, "a.bin", false, true),
            ("skip", 3, "a.bin", true, false),
            ("skip", 2, "a.bin", false, false),
            ("skip", 3, "gone.bin", false, false),
            ("overwrite", 3, "a.bin", false, false),
        ] {
            let db = Db::connect("sqlite::memory:").await.unwrap();
            db.insert_task(
                "other",
                "https://example.com/a.bin",
                name,
                &format!("{}/", from.join("tree").display()),
                1,
                7,
                "",
                "",
                "",
                0,
            )
            .await
            .unwrap();
            db.update_task_status("other", status, "").await.unwrap();
            db.set_exists_decision("other", decision).await.unwrap();
            let paths = acquire_move_paths(&db, &from, &to, &["tree".into()], resume).await;
            assert_eq!(paths.is_err(), refused, "{decision} {status} {name}");
        }
    }

    #[tokio::test]
    async fn bt_move_leases_allow_unrelated_publication_but_protect_both_trees() {
        use crate::publication::ReusePublication;

        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        std::fs::create_dir_all(from.join("tree")).unwrap();
        std::fs::create_dir_all(to.join("tree")).unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let _paths = acquire_move_paths(&db, &from, &to, &["tree".into()], false)
            .await
            .unwrap();
        let staged = root.path().join("incoming.part");
        std::fs::write(&staged, b"worker output").unwrap();
        let publication = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            ReusePublication::lock(&db),
        )
        .await
        .expect("unrelated publisher must not wait for the disk copy");
        let overwrite = crate::file_exists::OverwritePolicy::Any;
        let avoid = std::collections::HashSet::new();
        for dir in [&from, &to] {
            assert!(matches!(
                crate::output::claim_output_name_locked(
                    &publication,
                    &staged,
                    &dir.join("tree"),
                    "result",
                    &overwrite,
                    &avoid,
                    false,
                )
                .await,
                Err(crate::error::DownloadError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock
            ));
        }
        #[cfg(unix)]
        {
            let alias = root.path().join("alias");
            std::os::unix::fs::symlink(&to, &alias).unwrap();
            assert!(matches!(
                crate::output::claim_output_name_locked(
                    &publication,
                    &staged,
                    &alias.join("tree"),
                    "result",
                    &overwrite,
                    &avoid,
                    false,
                )
                .await,
                Err(crate::error::DownloadError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock
            ));
        }
        let name = crate::output::claim_output_name_locked(
            &publication,
            &staged,
            &to,
            "unrelated",
            &overwrite,
            &avoid,
            false,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(to.join(name)).unwrap(), b"worker output");
    }

    #[tokio::test]
    async fn interrupted_flat_marker_cleanup_does_not_reopen_committed_move() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        std::fs::create_dir(&from).unwrap();
        std::fs::create_dir(&to).unwrap();
        let name = "owned.bin";
        let from_file = from.join(name);
        std::fs::write(&from_file, b"torrent").unwrap();
        let from_path = from.to_str().unwrap();
        let to_path = to.to_str().unwrap();
        let task_id = "marker-cleanup";
        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        db.insert_task(
            task_id,
            "torrent-file://fixture.torrent",
            name,
            from_path,
            1,
            7,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            0,
        )
        .await
        .unwrap();
        let key = bt_move::journal_key(task_id);
        let flat_key = bt_downloader::FlatCompletionPaths::config_key(task_id);
        let stamp = bt_downloader::FlatFileStamp::read(&from_file)
            .unwrap()
            .unwrap();
        let flat = serde_json::json!({
            "info_hash": "fixture",
            "names": {},
            "published_files": { (name): stamp },
        });
        db.set_config(&flat_key, &flat.to_string()).await.unwrap();
        let journal = MoveJournal {
            from: from_path.to_owned(),
            to: to_path.to_owned(),
            names: vec![name.to_owned()],
            reseed: false,
            track_flat: Some(true),
        };
        db.set_config(&key, &journal.encode()).await.unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_file_move_intent BEFORE UPDATE OF value ON config \
             WHEN NEW.key = 'bt_completion_flat_marker-cleanup' \
             AND json_type(NEW.value, '$.relocation.private') = 'object' \
             BEGIN SELECT RAISE(ABORT, 'injected per-file intent failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert!(matches!(
            execute_move(&db, task_id, &journal, false, None).await,
            Err(MoveError::Split(message)) if message.contains("injected per-file intent failure")
        ));
        assert_eq!(std::fs::read(&from_file).unwrap(), b"torrent");
        assert!(!to.join(name).exists());
        sqlx::query("DROP TRIGGER reject_file_move_intent")
            .execute(db.pool())
            .await
            .unwrap();
        let (moved, paths) = execute_move(&db, task_id, &journal, true, None)
            .await
            .unwrap();
        assert_eq!(moved, 1);
        let marker = |dir: &Path| {
            std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.is_dir())
                .unwrap()
        };
        let from_marker = marker(&from);
        let to_marker = marker(&to);
        sqlx::query(
            "CREATE TRIGGER reject_marker_cleanup BEFORE INSERT ON config \
             WHEN NEW.key GLOB 'bt_flat_move_cleanup_*' \
             BEGIN SELECT RAISE(ABORT, 'injected marker cleanup handoff failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert!(
            commit_move_journal(&db, task_id, &journal, true)
                .await
                .unwrap_err()
                .to_string()
                .contains("injected marker cleanup handoff failure")
        );
        assert!(from_marker.is_dir());
        assert!(to_marker.is_dir());
        assert!(db.get_config(&key).await.unwrap().is_some());
        assert_eq!(
            db.load_task_by_id(task_id).await.unwrap().unwrap().save_dir,
            from_path
        );
        sqlx::query("DROP TRIGGER reject_marker_cleanup")
            .execute(db.pool())
            .await
            .unwrap();

        let foreign = to_marker.join("foreign");
        std::fs::write(&foreign, b"do not delete").unwrap();
        // Cleanup removes the first marker but cannot remove the second.
        commit_move_journal(&db, task_id, &journal, true)
            .await
            .unwrap();
        drop(paths);
        assert!(!from_marker.exists());
        assert_eq!(std::fs::read(&foreign).unwrap(), b"do not delete");
        assert_eq!(db.get_config(&key).await.unwrap(), None);
        assert_eq!(
            db.load_task_by_id(task_id).await.unwrap().unwrap().save_dir,
            to_path
        );
        assert!(
            bt_downloader::FlatCompletionPaths::load(&db, task_id)
                .await
                .unwrap()
                .unwrap()
                .owns_move_source(name, &to.join(name))
        );

        let detached_from = root.path().join("unmounted-from");
        let detached_to = root.path().join("unmounted-to");
        std::fs::rename(&from, &detached_from).unwrap();
        std::fs::rename(&to, &detached_to).unwrap();
        recover_move_marker_cleanups(&db).await;
        assert_eq!(
            db.list_config_with_prefix(MOVE_CLEANUP_PREFIX)
                .await
                .unwrap()
                .len(),
            1
        );
        std::fs::create_dir(&to).unwrap();
        recover_move_marker_cleanups(&db).await;
        let cleanups = db
            .list_config_with_prefix(MOVE_CLEANUP_PREFIX)
            .await
            .unwrap();
        assert_eq!(cleanups.len(), 1);
        let mut cleanup: MoveMarkerCleanup<'_> = serde_json::from_str(&cleanups[0].1).unwrap();
        assert_eq!(cleanup.removed, [true, false]);
        assert!(detached_to.join(to_marker.file_name().unwrap()).is_dir());
        std::fs::remove_dir(&to).unwrap();
        std::fs::rename(&detached_to, &to).unwrap();

        std::fs::remove_file(&foreign).unwrap();
        // Simulate new directory IDs and a stop after unlink but before
        // recording completion. The last durable state must already know
        // the current directory, so retry can accept the absent marker.
        cleanup.directories.swap(0, 1);
        let mut rejected: MoveMarkerCleanup<'_> = serde_json::from_str(&cleanups[0].1).unwrap();
        rejected.directories.swap(0, 1);
        assert!(
            rejected
                .clean(|state, durable| {
                    assert!(durable);
                    assert!(!state.removed[1]);
                    assert!(to_marker.is_dir());
                    Err(std::io::Error::other("injected directory rebind failure"))
                })
                .is_err()
        );
        assert!(to_marker.is_dir());
        let proof = std::cell::RefCell::new(String::new());
        assert!(
            cleanup
                .clean(|state, durable| {
                    if state.removed[1] {
                        assert!(!durable);
                        return Err(std::io::Error::other("interrupted after unlink"));
                    }
                    assert!(durable);
                    assert!(to_marker.is_dir());
                    *proof.borrow_mut() = serde_json::to_string(state).unwrap();
                    Ok(())
                })
                .is_err()
        );
        assert!(!to_marker.exists());
        db.set_config_durable(&cleanups[0].0, &proof.into_inner())
            .await
            .unwrap();
        recover_move_marker_cleanups(&db).await;
        assert!(!to_marker.exists());
        assert!(
            db.list_config_with_prefix(MOVE_CLEANUP_PREFIX)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(std::fs::read(to.join(name)).unwrap(), b"torrent");
    }

    #[tokio::test]
    async fn empty_bt_move_changes_missing_old_save_directory() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("removed");
        let to = root.path().join("new-parent/new");
        let from_path = from.to_str().unwrap();
        let to_path = to.to_str().unwrap();
        let task_id = "empty-flat-move";
        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        db.insert_task(
            task_id,
            "torrent-file://test.torrent",
            "main.bin",
            from_path,
            1,
            0,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            0,
        )
        .await
        .unwrap();
        db.update_task_status(task_id, 2, "").await.unwrap();
        db.set_config(
            &format!("bt_completion_flat_{task_id}"),
            r#"{"info_hash":"fixture","names":{}}"#,
        )
        .await
        .unwrap();
        let mut manager = DownloadManager::new(
            db.clone(),
            super::super::DownloadManagerConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: from_path.to_owned(),
                app_data_dir: String::new(),
                data_dir: root.path().to_path_buf(),
                bt_config: crate::bt_config::BtConfig {
                    enabled: false,
                    ..Default::default()
                },
                proxy_config: Default::default(),
                user_agent: String::new(),
            },
            Arc::new(crate::NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .unwrap();
        #[cfg(unix)]
        {
            fn reject_parent(dir: &Path) -> std::io::Result<()> {
                if dir.ends_with("new-parent") {
                    return Err(std::io::Error::other(
                        "injected destination barrier failure",
                    ));
                }
                crate::bt_durability::sync_dir(dir)
            }

            let key = bt_move::journal_key(task_id);
            // The first attempt creates the whole chain. The second must
            // still require the ancestor barrier despite the existing leaf.
            for _ in 0..2 {
                let result = manager
                    .begin_bt_move_inner(task_id, to_path, |to| {
                        prepare_move_destination(to, reject_parent)
                    })
                    .await;
                assert!(matches!(result, Err(BtTaskOpError::Operation(message))
                        if message.contains("injected destination barrier failure")));
                assert!(to.is_dir());
                assert!(db.get_config(&key).await.unwrap().is_none());
                assert!(!manager.bt_moves.is_running(task_id));
                assert_eq!(
                    db.load_task_by_id(task_id).await.unwrap().unwrap().save_dir,
                    from_path
                );
            }
        }
        let BtMoveStart::Started(job) = manager.begin_bt_move(task_id, to_path).await.unwrap()
        else {
            panic!("the paused task should allow changing its save directory");
        };
        manager.finish_bt_move(job.await).await.unwrap();
        let task = db.load_task_by_id(task_id).await.unwrap().unwrap();
        assert_eq!(Path::new(&task.save_dir), to.as_path());
        assert_eq!(task.status, 2);
        assert!(to.is_dir());
        assert!(!from.exists());
        assert!(!manager.bt_move_pending(task_id).await);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn untracked_bt_move_does_not_require_ntfs_preparation() {
        for existing in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let from = root.path().join("old");
            let to = root.path().join("existing");
            std::fs::create_dir(&from).unwrap();
            if existing {
                std::fs::create_dir(&to).unwrap();
            }
            std::fs::write(from.join("main.bin"), b"torrent data").unwrap();
            let from_path = from.to_str().unwrap();
            let to_path = to.to_str().unwrap();
            let task_id = "completed-untracked-move";
            let db = Db::connect("sqlite::memory:").await.unwrap();
            db.seed_builtin_queues().await.unwrap();
            db.insert_task(
                task_id,
                "torrent-file://test.torrent",
                "main.bin",
                from_path,
                1,
                0,
                "",
                crate::model::MAIN_QUEUE_ID,
                "",
                0,
            )
            .await
            .unwrap();
            db.update_task_status(task_id, 3, "").await.unwrap();
            let mut manager = DownloadManager::new(
                db.clone(),
                super::super::DownloadManagerConfig {
                    max_concurrent: 1,
                    speed_limit_bps: 0,
                    upload_limit_bps: 0,
                    default_save_dir: from_path.to_owned(),
                    app_data_dir: String::new(),
                    data_dir: root.path().to_path_buf(),
                    bt_config: crate::bt_config::BtConfig {
                        enabled: false,
                        ..Default::default()
                    },
                    proxy_config: Default::default(),
                    user_agent: String::new(),
                },
                Arc::new(crate::NoopSink),
                Arc::new(crate::NoopSelection),
            )
            .unwrap();
            let BtMoveStart::Started(job) = manager
                .begin_bt_move_inner(task_id, to_path, |_| {
                    Err(std::io::ErrorKind::Unsupported.into())
                })
                .await
                .unwrap()
            else {
                panic!("an untracked move should start without NTFS preparation");
            };
            manager.finish_bt_move(job.await).await.unwrap();
            assert!(!from.join("main.bin").exists());
            assert_eq!(std::fs::read(to.join("main.bin")).unwrap(), b"torrent data");
            assert_eq!(
                db.load_task_by_id(task_id).await.unwrap().unwrap().save_dir,
                to_path
            );
        }
    }

    #[tokio::test]
    async fn empty_bt_move_does_not_skip_an_in_flight_relocation() {
        let root = tempfile::tempdir().unwrap();
        let to = root.path().join("to");
        std::fs::create_dir(&to).unwrap();
        let mut journal = MoveJournal {
            from: root.path().join("offline").to_str().unwrap().to_owned(),
            to: to.to_str().unwrap().to_owned(),
            names: Vec::new(),
            reseed: false,
            track_flat: Some(true),
        };
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let flat = r#"{
            "info_hash":"fixture",
            "names":{},
            "relocation":{
                "name":"extra.bin",
                "reverse":false,
                "source":{"identity":[3,7],"len":4},
                "private":null
            }
        }"#;
        db.set_config("bt_completion_flat_pending", flat)
            .await
            .unwrap();

        for track_flat in [Some(true), None, Some(false)] {
            journal.track_flat = track_flat;
            assert!(matches!(
                execute_move(&db, "pending", &journal, true, None).await,
                Err(MoveError::Split(_))
            ));
        }
        assert_eq!(
            db.get_config("bt_completion_flat_pending")
                .await
                .unwrap()
                .as_deref(),
            Some(flat)
        );
    }

    #[tokio::test]
    async fn unfinished_flat_move_blocks_retry_and_keeps_its_protection_after_status_change() {
        use super::super::DownloadManagerConfig;

        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let to = root.path().join("to");
        std::fs::create_dir(&from).unwrap();
        let src = from.join("extra.bin");
        let dst = to.join("extra.bin");
        std::fs::write(&src, b"torrent").unwrap();
        let file = std::fs::File::open(&src).unwrap();
        let meta = file.metadata().unwrap();
        let ownership = serde_json::json!({
            "info_hash": "fixture",
            "names": {},
            "published_files": {
                "extra.bin": {
                    "identity": crate::file_hash::handle_file_identity(&file).unwrap(),
                    "len": meta.len(),
                    "created": meta.created().ok(),
                    "modified": meta.modified().ok()
                }
            }
        })
        .to_string();
        drop(file);

        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        let task_id = "split-flat-move";
        let from_path = from.to_str().unwrap();
        let to_path = to.to_str().unwrap();
        db.insert_task(
            task_id,
            "torrent-file://test.torrent",
            "main.bin",
            from_path,
            1,
            7,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            0,
        )
        .await
        .unwrap();
        db.update_task_status(task_id, 2, "").await.unwrap();
        let ownership_key = format!("bt_completion_flat_{task_id}");
        db.set_config(&ownership_key, &ownership).await.unwrap();
        let mut manager = DownloadManager::new(
            db.clone(),
            DownloadManagerConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: from_path.to_owned(),
                app_data_dir: String::new(),
                data_dir: root.path().to_path_buf(),
                bt_config: crate::bt_config::BtConfig {
                    enabled: false,
                    ..Default::default()
                },
                proxy_config: Default::default(),
                user_agent: String::new(),
            },
            Arc::new(crate::NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .unwrap();

        sqlx::query(
            "CREATE TRIGGER reject_move_intent BEFORE INSERT ON config \
             WHEN NEW.key = 'bt_move_split-flat-move' \
             BEGIN SELECT RAISE(ABORT, 'injected move intent failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let failure = manager.begin_bt_move(task_id, to_path).await;
        assert!(
            matches!(failure, Err(error) if error.to_string().contains("injected move intent failure"))
        );
        assert_eq!(std::fs::read(&src).unwrap(), b"torrent");
        assert!(!dst.exists());
        sqlx::query("DROP TRIGGER reject_move_intent")
            .execute(db.pool())
            .await
            .unwrap();

        let BtMoveStart::Started(job) = manager.begin_bt_move(task_id, to_path).await.unwrap()
        else {
            panic!("the paused task should record a move immediately");
        };
        drop(job); // Interrupted before the worker touches the data.
        std::fs::write(&dst, b"foreign").unwrap();
        manager.recover_bt_moves().await;
        let blocked = db.load_task_by_id(task_id).await.unwrap().unwrap();
        assert_eq!(blocked.status, 4);
        assert!(blocked.error_message.contains("extra.bin"));
        let generation = manager.runs.last_generation();
        manager.resume_task(task_id).await;
        manager.resume_task_auto(task_id).await;
        manager.batch_resume(&[task_id.to_owned()]).await;
        assert_eq!(
            manager.runs.last_generation(),
            generation,
            "retry started despite the move"
        );

        db.update_task_status(task_id, 3, "").await.unwrap();
        for ownership_remains in [true, false] {
            if !ownership_remains {
                db.delete_config(&ownership_key).await.unwrap();
            }
            manager.recover_bt_moves().await;
            assert_eq!(std::fs::read(&src).unwrap(), b"torrent");
            assert_eq!(std::fs::read(&dst).unwrap(), b"foreign");
            let task = db.load_task_by_id(task_id).await.unwrap().unwrap();
            assert_eq!(task.save_dir, from_path);
            assert!(
                db.get_config(&bt_move::journal_key(task_id))
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        db.set_config(&ownership_key, &ownership).await.unwrap();
        std::fs::remove_file(&dst).unwrap();
        manager.recover_bt_moves().await;
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"torrent");
        let task = db.load_task_by_id(task_id).await.unwrap().unwrap();
        assert_eq!(task.save_dir, to_path);
        assert_eq!(
            db.get_config(&bt_move::journal_key(task_id)).await.unwrap(),
            None
        );
    }

    #[test]
    fn move_target_rejects_own_data_aliases_and_taken_names() {
        let root =
            std::env::temp_dir().join(format!("fluxdown-move-target-{}", uuid::Uuid::new_v4()));
        let from = root.join("from");
        let to = root.join("to");
        std::fs::create_dir_all(from.join("Show/Season 1")).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let names = vec!["Show".to_owned()];

        assert!(check_move_target(&from, &to, &names).is_ok());
        // 目标还不存在也能判断，且判断本身不建目录。
        assert!(check_move_target(&from, &to.join("new/deeper"), &names).is_ok());
        assert!(!to.join("new").exists());
        // 搬进自己的数据里（已存在 / 还不存在的目录）。
        for inside in [from.join("Show/Season 1"), from.join("Show/not yet/here")] {
            assert!(
                matches!(
                    check_move_target(&from, &inside, &names),
                    Err(BtTaskOpError::InvalidArgument(_))
                ),
                "{inside:?}"
            );
        }
        assert!(!from.join("Show/not yet").exists());
        // 当前目录的另一种写法。
        assert!(matches!(
            check_move_target(&from, &root.join("to/../from"), &names),
            Err(BtTaskOpError::Conflict(_))
        ));
        // 目标里已有同名条目。
        std::fs::create_dir_all(to.join("Show")).unwrap();
        assert!(matches!(
            check_move_target(&from, &to, &names),
            Err(BtTaskOpError::Conflict(_))
        ));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn move_target_sees_through_symlinked_folders() {
        let root =
            std::env::temp_dir().join(format!("fluxdown-move-link-{}", uuid::Uuid::new_v4()));
        let from = root.join("from");
        std::fs::create_dir_all(from.join("Show/inner")).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&from, &link).unwrap();
        let names = vec!["Show".to_owned()];
        assert!(matches!(
            check_move_target(&from, &link, &names),
            Err(BtTaskOpError::Conflict(_))
        ));
        assert!(matches!(
            check_move_target(&from, &link.join("Show/inner"), &names),
            Err(BtTaskOpError::InvalidArgument(_))
        ));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn session_renames_convert_indices_and_paths() {
        let table = std::collections::BTreeMap::from([
            (0u32, "a/b.mkv".to_owned()),
            (7, "c.srt".to_owned()),
        ]);
        let converted = session_renames(&table);
        assert_eq!(converted.get(&0), Some(&PathBuf::from("a/b.mkv")));
        assert_eq!(converted.get(&7), Some(&PathBuf::from("c.srt")));
        assert_eq!(converted.len(), 2);
    }
}
