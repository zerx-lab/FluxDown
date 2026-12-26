//! 浏览器代管下载的归档：跨卷时要复制整个文件，因此搬移在 actor 之外进行。
//!
//! 宿主依次调用 [`DownloadManager::begin_browser_archive`]、[`BrowserArchiveJob::run`]（独立任务）
//! 与 [`DownloadManager::finish_browser_archive`]。归档期间登记保留，删除任务即取消搬移。

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use tokio_util::sync::{CancellationToken, DropGuard};

use super::DownloadManager;
use crate::db::Db;
use crate::downloader;
use crate::error::DbError;
use crate::events::EngineEvent;
use crate::logger::log_info;
use crate::model::TaskInfo;

/// 进行中的归档；丢弃即取消搬移。
pub(super) struct Archiving {
    _cancel: DropGuard,
    /// 文件已落位且新位置已落库时的文件大小；只在持有发布锁时写入。
    published: Arc<OnceLock<i64>>,
}

/// 一次归档搬移。
pub struct BrowserArchiveJob {
    db: Db,
    task_id: String,
    source: PathBuf,
    target_dir: String,
    file_name: String,
    cancel: CancellationToken,
    published: Arc<OnceLock<i64>>,
}

/// 搬移结果；必须交回 [`DownloadManager::finish_browser_archive`]。
#[must_use]
pub struct BrowserArchiveOutcome {
    task_id: String,
    cancel: CancellationToken,
    /// 落位文件的大小。
    result: Result<i64, String>,
}

fn db_error(error: DbError) -> String {
    format!("db: {error:#}")
}

fn unknown_task(task_id: &str) -> String {
    format!("unknown or inactive browser-hosted task: {task_id}")
}

impl DownloadManager {
    /// 浏览器落盘完成：确定目标目录与文件名，返回要在 actor 外执行的搬移。
    ///
    /// # Errors
    /// 任务没有登记为浏览器代管、已在归档，或读不到任务；后者把任务收口为失败。
    pub async fn begin_browser_archive(
        &mut self,
        task_id: &str,
        source: &Path,
        final_file_name: Option<&str>,
    ) -> Result<BrowserArchiveJob, String> {
        let Some(hosted) = self
            .browser_hosted_tasks
            .get_mut(task_id)
            .filter(|hosted| hosted.archiving.is_none())
        else {
            return Err(unknown_task(task_id));
        };
        let task = match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) => task,
            Ok(None) => {
                self.browser_hosted_tasks.remove(task_id);
                return Err(format!("task not found: {task_id}"));
            }
            Err(error) => {
                let last_bytes = hosted.last_bytes;
                self.browser_hosted_tasks.remove(task_id);
                return self
                    .fail_browser_archive(task_id, db_error(error), last_bytes)
                    .await;
            }
        };
        let candidate = final_file_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .or_else(|| source.file_name().and_then(|name| name.to_str()))
            .map(crate::naming::sanitize_filename)
            .unwrap_or_default();
        let file_name = if candidate.is_empty() {
            task.file_name
        } else {
            candidate
        };
        let target_dir = hosted
            .category_route
            .as_ref()
            .and_then(|route| route.save_dir_for(&file_name, &task.url, &task.url))
            .map(str::to_owned)
            .or_else(|| (!hosted.base_dir.is_empty()).then(|| hosted.base_dir.clone()))
            .unwrap_or(task.save_dir);
        let cancel = CancellationToken::new();
        let published = Arc::new(OnceLock::new());
        hosted.archiving = Some(Archiving {
            _cancel: cancel.clone().drop_guard(),
            published: published.clone(),
        });
        Ok(BrowserArchiveJob {
            db: self.db.clone(),
            task_id: task_id.to_owned(),
            source: source.to_owned(),
            target_dir,
            file_name,
            cancel,
            published,
        })
    }

    /// 该任务的归档还没有交回结果。
    pub(super) fn archive_running(&self, task_id: &str) -> bool {
        self.browser_hosted_tasks
            .get(task_id)
            .is_some_and(|hosted| hosted.archiving.is_some())
    }

    /// 归档已落位、结果还没交回：先写归属与状态 3，删除据此认领成品。删除文件时须持有发布锁，
    /// 否则归档可能紧接着才落位。返回是否改动了任务行。
    pub(super) async fn claim_archived_output(&self, task_id: &str) -> Result<bool, DbError> {
        let published = self
            .browser_hosted_tasks
            .get(task_id)
            .and_then(|hosted| hosted.archiving.as_ref())
            .is_some_and(|archiving| archiving.published.get().is_some());
        if published {
            self.db.set_browser_output_placed(task_id, true).await?;
            self.db.update_task_status(task_id, 3, "").await?;
        }
        Ok(published)
    }

    /// 还有归档没有交回结果。
    #[must_use]
    pub fn is_archiving(&self) -> bool {
        self.browser_hosted_tasks
            .values()
            .any(|hosted| hosted.archiving.is_some())
    }

    /// 停机等不到归档时取消它们：没落位的保留浏览器文件；已落位的补写完成，否则重启后任务显示
    /// 未完成，成品却已在目标目录。目标盘没有响应时归档会一直握着发布锁，最多等 `wait`；之后不再
    /// 读盘，不拖住引擎停机。
    pub async fn abandon_browser_archives(&mut self, wait: std::time::Duration) {
        let mut abandoned = Vec::new();
        for (task_id, hosted) in &mut self.browser_hosted_tasks {
            if let Some(archiving) = hosted.archiving.take() {
                abandoned.push((task_id.clone(), archiving.published));
            }
        }
        if abandoned.is_empty() {
            return;
        }
        // 归档从落位到写好新位置都握着发布锁，并在拿到锁后检查取消：此后不会再有新的落位。
        if tokio::time::timeout(wait, self.db.lock_reuse_publication())
            .await
            .is_err()
        {
            log_info!("[manager] file publication still busy while abandoning browser archives");
        }
        for (task_id, published) in abandoned {
            let Some(&size) = published.get() else {
                continue;
            };
            self.browser_hosted_tasks.remove(&task_id);
            if let Err(error) = self.commit_browser_archive(&task_id, size).await {
                log_info!("[manager] commit archive of {task_id} at shutdown failed: {error}");
            }
        }
    }

    /// 提交归档结果并推进任务到 `Completed(3)`。
    ///
    /// # Errors
    /// 任务在归档期间被删除，或搬移 / 落库失败；失败会把任务收口为 `Failed(4)`，不会停在
    /// 「下载中」。
    pub async fn finish_browser_archive(
        &mut self,
        outcome: BrowserArchiveOutcome,
    ) -> Result<TaskInfo, String> {
        let BrowserArchiveOutcome {
            task_id,
            cancel,
            result,
        } = outcome;
        // 登记随删除一起移除，移除即取消。
        if cancel.is_cancelled() {
            return Err(unknown_task(&task_id));
        }
        let Some(hosted) = self.browser_hosted_tasks.remove(&task_id) else {
            return Err(unknown_task(&task_id));
        };
        let committed = match result {
            Ok(size) => self.commit_browser_archive(&task_id, size).await,
            Err(error) => Err(error),
        };
        match committed {
            Ok(task) => Ok(task),
            Err(error) => {
                self.fail_browser_archive(&task_id, error, hosted.last_bytes)
                    .await
            }
        }
    }

    async fn commit_browser_archive(&self, task_id: &str, size: i64) -> Result<TaskInfo, String> {
        self.db
            .set_browser_output_placed(task_id, true)
            .await
            .map_err(db_error)?;
        self.db
            .update_task_total_bytes(task_id, size)
            .await
            .map_err(db_error)?;
        self.db
            .update_task_progress(task_id, size)
            .await
            .map_err(db_error)?;
        self.db
            .update_task_status(task_id, 3, "")
            .await
            .map_err(db_error)?;
        let done = self
            .db
            .load_task_by_id(task_id)
            .await
            .map_err(db_error)?
            .ok_or_else(|| format!("completed task missing: {task_id}"))?;
        self.sink
            .emit(EngineEvent::TaskChanged(Box::new(done.clone())));
        let completed =
            self.webhook_event_from_task(crate::model::WebhookEventKind::TaskCompleted, &done);
        self.emit_task_event(completed);
        log_info!(
            "[manager] browser-hosted download completed: {} → {}/{} ({} bytes)",
            task_id,
            done.save_dir,
            done.file_name,
            size
        );
        Ok(done)
    }

    async fn fail_browser_archive<T>(
        &mut self,
        task_id: &str,
        error: String,
        last_bytes: i64,
    ) -> Result<T, String> {
        log_info!(
            "[manager] browser-hosted download archive failed: {} ({})",
            task_id,
            error
        );
        if let Err(mark_error) = self
            .mark_browser_download_failed(task_id, &error, Some(last_bytes))
            .await
        {
            crate::logger::report_warning(
                "download-manager",
                "mark failed browser-hosted task",
                &mark_error,
            );
        }
        Err(error)
    }
}

impl BrowserArchiveJob {
    /// 把浏览器落盘的文件移入目标目录。
    pub async fn run(self) -> BrowserArchiveOutcome {
        let result = self.archive().await;
        BrowserArchiveOutcome {
            task_id: self.task_id,
            cancel: self.cancel,
            result,
        }
    }

    /// 成品已落位，从此归本任务所有。写不进去时由完成提交补写。
    async fn own_output(&self) {
        if let Err(error) = self.db.set_browser_output_placed(&self.task_id, true).await {
            crate::logger::report_warning("download-manager", "own browser output", &error);
        }
    }

    async fn archive(&self) -> Result<i64, String> {
        // 拒绝符号链接，防止任意路径搬移。
        let meta = tokio::fs::symlink_metadata(&self.source)
            .await
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    downloader::BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE.to_owned()
                } else {
                    format!("stat browser download file: {error:#}")
                }
            })?;
        if !meta.file_type().is_file() {
            return Err("browser download source must be a regular file".to_owned());
        }
        let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
        if self.cancel.is_cancelled() {
            return Err(unknown_task(&self.task_id));
        }
        let target = Path::new(&self.target_dir);
        let already_in_place = match (
            tokio::fs::canonicalize(&self.source).await,
            tokio::fs::canonicalize(target.join(&self.file_name)).await,
        ) {
            (Ok(source), Ok(target)) => source == target,
            _ => false,
        };
        if already_in_place {
            let _publication = self.db.lock_reuse_publication().await;
            if self.cancel.is_cancelled() {
                return Err(unknown_task(&self.task_id));
            }
            if !self
                .db
                .set_task_location(&self.task_id, &self.target_dir, &self.file_name)
                .await
                .map_err(db_error)?
            {
                return Err(unknown_task(&self.task_id));
            }
            self.own_output().await;
            self.published.get_or_init(|| size);
        } else {
            let moved = crate::category_route::move_unless_cancelled(
                &self.db,
                &self.source,
                target,
                &self.file_name,
                &self.cancel,
            )
            .await
            .map_err(|error| format!("move browser download file: {error:#}"))?;
            moved
                .record_location(&self.db, &self.task_id, &self.source, &self.target_dir)
                .await
                .map_err(db_error)?;
            self.own_output().await;
            // 发布锁随 `moved` 释放：删除拿到锁时要么看不到成品，要么看得到这个标记。
            self.published.get_or_init(|| size);
            drop(moved);
        }
        Ok(size)
    }
}
