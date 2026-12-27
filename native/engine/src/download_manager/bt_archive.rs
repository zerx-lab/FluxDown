//! Single-selected-file BT classification, followed by the normal journaled storage move.
//! Recognition and copying never run in the owner actor. The persisted routing authorization
//! is consumed at first completion so reseeding or a later selection cannot move it again.
//! A pending record written in the same transaction survives until the storage move has its own
//! journal (or no move is needed), so quitting in between does not lose the archive.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::FutureExt;
use tokio::sync::{Mutex, mpsc};

use super::{BtMoveOutcome, BtMoveStart, DownloadManager, TaskDone, TaskDonePhase};
use crate::bt_task_files::TorrentFileFact;
use crate::category_route::CategoryRoute;
use crate::model::TaskInfo;

/// 会话重建、重新校验或文件校验挡住搬移时，隔多久再试。
const ARCHIVE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

pub(super) enum WorkResult {
    Pending,
    Plan {
        from: String,
        target: Result<Option<String>, String>,
    },
    Moved(BtMoveOutcome),
}

/// 归档授权已消费、搬移还没开始。`from` 不再是任务目录时作废（用户自己搬走了）。
#[derive(serde::Serialize, serde::Deserialize)]
struct PendingArchive {
    from: String,
    route: String,
}

type Results = Arc<Mutex<HashMap<String, WorkResult>>>;

impl DownloadManager {
    pub(super) async fn schedule_bt_archive(&self, task: &TaskInfo) -> anyhow::Result<()> {
        let column = self.db.load_task_category_route(&task.task_id).await?;
        let Some(route) = CategoryRoute::from_column(&task.task_id, &column)
            .filter(|route| !route.base_dir.is_empty())
        else {
            return Ok(());
        };
        let mut consumed = route.clone();
        consumed.base_dir.clear();
        let pending = serde_json::to_string(&PendingArchive {
            from: task.save_dir.clone(),
            route: column,
        })?;
        self.db
            .begin_bt_archive(&task.task_id, &consumed.to_column()?, &pending)
            .await?;
        if !self.plan_bt_archive(task, route).await? {
            self.forget_pending_archive(&task.task_id).await;
        }
        Ok(())
    }

    /// 启动时补做上次没来得及开始的归档。须在 [`Self::recover_bt_moves`] 之后。
    pub(super) async fn resume_pending_archives(&self) {
        use crate::db::BT_PENDING_ARCHIVE_PREFIX;
        let rows = match self
            .db
            .list_config_with_prefix(BT_PENDING_ARCHIVE_PREFIX)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                crate::logger::report_warning("BT", "load pending archives", &error);
                return;
            }
        };
        for (key, value) in rows {
            let Some(task_id) = key.strip_prefix(BT_PENDING_ARCHIVE_PREFIX) else {
                continue;
            };
            let task = match self.db.load_task_by_id(task_id).await {
                Ok(task) => task,
                Err(error) => {
                    crate::logger::report_warning("BT", "load pending archive task", &error);
                    continue;
                }
            };
            let ready = serde_json::from_str::<PendingArchive>(&value)
                .ok()
                .zip(task)
                .filter(|(pending, task)| task.status == 3 && task.save_dir == pending.from)
                .and_then(|(pending, task)| {
                    CategoryRoute::from_column(task_id, &pending.route).map(|route| (task, route))
                });
            let planned = match ready {
                Some((task, route)) => match self.plan_bt_archive(&task, route).await {
                    Ok(planned) => planned,
                    Err(error) => {
                        crate::logger::report_warning("BT", "resume archive", error.as_ref());
                        continue;
                    }
                },
                None => false,
            };
            if !planned {
                self.forget_pending_archive(task_id).await;
            }
        }
    }

    async fn forget_pending_archive(&self, task_id: &str) {
        let key = format!("{}{task_id}", crate::db::BT_PENDING_ARCHIVE_PREFIX);
        if let Err(error) = self.db.delete_config(&key).await {
            crate::logger::report_warning("BT", "clear pending archive", &error);
        }
    }

    /// 识别内容并决定归档目录，结果经回执通道回来。返回 `false` 表示不需要归档。
    async fn plan_bt_archive(&self, task: &TaskInfo, route: CategoryRoute) -> anyhow::Result<bool> {
        let live = match &self.bt_session {
            Some(bt) => bt.live_task_files(&task.task_id).await,
            None => None,
        };
        let single = if let Some(live) = live {
            single_file(&live.files, |index| {
                live.levels.get(index).is_some_and(|level| *level > 0)
            })
        } else {
            // 会话正在重建：按落库的种子布局与文件选择判断。
            let Some(layout) = self.stored_bt_layout(task).await? else {
                return Ok(false);
            };
            let selected = self
                .db
                .load_bt_selected_files(&task.task_id)
                .await?
                .unwrap_or_default();
            let all = selected.is_empty() || selected.iter().any(|index| *index < 0);
            single_file(&layout.files, |index| {
                all || i32::try_from(index).is_ok_and(|index| selected.contains(&index))
            })
        };
        let Some((index, size)) = single else {
            return Ok(false);
        };
        let task = task.clone();
        let sidecar = crate::bt_partfile::sidecar_path(&self.app_data_dir, &task.task_id);
        let interceptor = self
            .task_interceptor(&task.task_id, &task.url, &task.url)
            .await;
        if !interceptor.has_archivers() {
            return Ok(false);
        }
        let cancel = self.archive_cancel.clone();
        let results = self.bt_archive_results.clone();
        let sender = self.done_tx.clone();
        let completion_hooks = self.db.completion_hook_outputs.clone();
        // 收尾清理期间搬移会被拒；归档授权已消费，不能就此跳过。
        let cleanup = self.after_commits.get(&task.task_id).cloned();
        results
            .lock()
            .await
            .insert(task.task_id.clone(), WorkResult::Pending);
        let local_work = crate::transfer_activity::LocalWorkGuard::new(self.sink.clone());
        tokio::spawn(async move {
            let _local_work = local_work;
            let work = async {
                if let Some(cleanup) = cleanup {
                    cleanup.cancelled().await;
                }
                let root = PathBuf::from(&task.save_dir);
                completion_hooks.wait_for(&root.join(&task.file_name)).await;
                let top = task.file_name.clone();
                let path = tokio::task::spawn_blocking(move || {
                    selected_path(&sidecar, &root, &top, index, size)
                })
                .await
                .map_err(|error| format!("archive file lookup failed: {error:#}"))??;
                crate::category_route::bt_archive_target(
                    &task,
                    &route,
                    path,
                    interceptor.as_ref(),
                    cancel,
                )
                .await
            };
            let target = std::panic::AssertUnwindSafe(work)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err("BT archive classification panicked".to_owned()));
            publish(
                results,
                sender,
                task.task_id,
                WorkResult::Plan {
                    from: task.save_dir,
                    target,
                },
            )
            .await;
        });
        Ok(true)
    }

    /// 归档授权已消费：此刻不能搬时过一会儿带着同一计划再来。
    async fn retry_bt_archive(&self, task_id: &str, from: String, target: String) {
        let results = self.bt_archive_results.clone();
        let sender = self.done_tx.clone();
        let cancel = self.archive_cancel.clone();
        let id = task_id.to_owned();
        results.lock().await.insert(id.clone(), WorkResult::Pending);
        let local_work = crate::transfer_activity::LocalWorkGuard::new(self.sink.clone());
        tokio::spawn(async move {
            let _local_work = local_work;
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(ARCHIVE_RETRY_DELAY) => {}
            }
            let plan = WorkResult::Plan {
                from,
                target: Ok(Some(target)),
            };
            publish(results, sender, id, plan).await;
        });
    }

    pub(super) async fn commit_bt_archive_work(&mut self, task_id: &str) {
        let result = self.bt_archive_results.lock().await.remove(task_id);
        let mut offline = false;
        match result {
            Some(WorkResult::Plan {
                from,
                target: Ok(Some(target)),
            }) => {
                match self.db.load_task_by_id(task_id).await {
                    Ok(Some(task)) if task.status == 3 && task.save_dir == from => {}
                    Ok(_) => {
                        self.forget_pending_archive(task_id).await;
                        return;
                    }
                    Err(error) => {
                        crate::logger::report_warning("BT", "reload archive task", &error);
                        return;
                    }
                }
                let busy = self.bt_rebuild.is_some()
                    || self.integrity_checks.is_running(task_id)
                    || self.file_hash_jobs.is_running(task_id)
                    || self
                        .bt_session
                        .as_ref()
                        .is_some_and(|bt| bt.is_reseeding(task_id));
                let started = if busy {
                    Ok(BtMoveStart::Wait)
                } else {
                    self.begin_bt_move(task_id, &target).await
                };
                match started {
                    Ok(BtMoveStart::Started(job)) => {
                        // 搬移日志已写下，之后由它接手。
                        self.forget_pending_archive(task_id).await;
                        let results = self.bt_archive_results.clone();
                        let sender = self.done_tx.clone();
                        let id = task_id.to_owned();
                        results.lock().await.insert(id.clone(), WorkResult::Pending);
                        let local_work =
                            crate::transfer_activity::LocalWorkGuard::new(self.sink.clone());
                        tokio::spawn(async move {
                            let _local_work = local_work;
                            let result = match std::panic::AssertUnwindSafe(job)
                                .catch_unwind()
                                .await
                            {
                                Ok(outcome) => WorkResult::Moved(outcome),
                                Err(_) => WorkResult::Plan {
                                    from: String::new(),
                                    target: Err(
                                        "BT archive move panicked; journal retained for recovery"
                                            .to_owned(),
                                    ),
                                },
                            };
                            publish(results, sender, id, result).await;
                        });
                        return;
                    }
                    Ok(BtMoveStart::Unchanged) => {}
                    Ok(BtMoveStart::Wait) => {
                        self.retry_bt_archive(task_id, from, target).await;
                        return;
                    }
                    Err(error) => {
                        crate::logger::report_warning("BT", "start archive storage move", &error)
                    }
                }
            }
            Some(WorkResult::Moved(outcome)) => {
                if let Err(error) = self.finish_bt_move(outcome).await {
                    crate::logger::report_warning("BT", "finish archive storage move", &error);
                }
            }
            Some(WorkResult::Plan {
                from,
                target: Err(error),
            }) => {
                tracing::warn!(task_id, error, "BT content archive skipped");
                // 盘没挂上：待办留到下次启动。
                offline = !from.is_empty() && !tokio::fs::try_exists(&from).await.unwrap_or(false);
            }
            Some(WorkResult::Plan {
                target: Ok(None), ..
            })
            | Some(WorkResult::Pending)
            | None => {}
        }
        // 停机打断的识别留到下次启动补做。
        if !offline && !self.archive_cancel.is_cancelled() {
            self.forget_pending_archive(task_id).await;
        }
        if let Some(algorithm) = self.hash_after_download {
            self.spawn_auto_file_hash(task_id, algorithm, None).await;
        }
    }
}

/// 唯一被选中的非填充文件的（序号, 大小）；没有或不止一个返回 `None`。
fn single_file(
    files: &[TorrentFileFact],
    selected: impl Fn(usize) -> bool,
) -> Option<(usize, u64)> {
    let mut chosen = files
        .iter()
        .enumerate()
        .filter(|(index, file)| !file.padding && selected(*index));
    let (index, file) = chosen.next()?;
    chosen.next().is_none().then_some((index, file.size))
}

fn selected_path(
    sidecar: &Path,
    root: &Path,
    top: &str,
    index: usize,
    size: u64,
) -> Result<PathBuf, String> {
    let path = match crate::bt_partfile::load_sidecar_layout(sidecar, root)? {
        Some(layout) => layout
            .selected_path(index)
            .map(Path::to_path_buf)
            .ok_or_else(|| "selected BT file is absent from the final storage map".to_owned())?,
        None => root.join(top),
    };
    let canonical = std::fs::canonicalize(&path)
        .map_err(|error| format!("resolve BT archive file: {error:#}"))?;
    let root = std::fs::canonicalize(root)
        .map_err(|error| format!("resolve BT archive root: {error:#}"))?;
    let metadata = std::fs::metadata(&canonical)
        .map_err(|error| format!("stat BT archive file: {error:#}"))?;
    if !canonical.starts_with(root) || !metadata.is_file() || metadata.len() != size {
        return Err("BT archive requires one complete file inside the task root".to_owned());
    }
    Ok(canonical)
}

async fn publish(results: Results, sender: mpsc::Sender<TaskDone>, id: String, result: WorkResult) {
    results.lock().await.insert(id.clone(), result);
    if !super::send_task_done(
        &sender,
        TaskDone {
            task_id: id.clone(),
            generation: 0,
            phase: TaskDonePhase::BtArchiveWorkReady,
        },
    )
    .await
    {
        results.lock().await.remove(&id);
    }
}
