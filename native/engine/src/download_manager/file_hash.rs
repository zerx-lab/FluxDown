//! 完成后哈希的排程与落库。

use super::DownloadManager;
use crate::events::EngineEvent;
use crate::file_hash::FileHashError;
use crate::file_hash::VerifiedFile;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::path_guard::task_target_path;
use tokio::sync::mpsc;

/// 一次哈希作业的结果，回流宿主 actor 发布任务行。
#[derive(Debug)]
pub struct FileHashOutcome {
    pub(crate) task_id: String,
    /// 计算开始时任务的 `completed_at`（写回代际）。
    pub(crate) completed_at: String,
    pub(crate) save_dir: String,
    pub(crate) file_name: String,
    pub(crate) expected_hash: Option<String>,
    pub(crate) guard: crate::task_jobs::TaskJobGuard,
    /// The digest (`algo=hex`) already recorded by the worker.
    pub(crate) result: Result<String, FileHashError>,
}

impl FileHashOutcome {
    /// 作业所属任务。
    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    pub(crate) async fn persist(
        &self,
        db: &crate::db::Db,
        path: std::path::PathBuf,
        spec: &str,
        verified: VerifiedFile,
    ) -> Result<(), FileHashError> {
        let token = self.guard.token();
        let _publication = tokio::select! {
            biased;
            () = token.cancelled() => return Err(FileHashError::Cancelled),
            guard = db.lock_reuse_publication() => guard,
        };
        if db.is_bt_move_path(&path).await {
            return Err(FileHashError::Stale);
        }
        // Keep the original file handle alive through the conditional update.
        let _verified = tokio::task::spawn_blocking(move || {
            verified.recheck(&path)?;
            Ok::<_, FileHashError>(verified)
        })
        .await
        .map_err(|error| FileHashError::Failed(format!("hash identity check failed: {error}")))??;
        if token.is_cancelled() {
            return Err(FileHashError::Cancelled);
        }
        let updated = db
            .commit_task_file_hash(
                &self.task_id,
                &self.completed_at,
                (&self.save_dir, &self.file_name),
                spec,
            )
            .await
            .map_err(|error| FileHashError::Failed(format!("{error:#}")))?;
        updated.then_some(()).ok_or(FileHashError::Stale)
    }
}

impl DownloadManager {
    /// 取出「下载完成后计算哈希」的结果回流接收端：宿主 actor 收到后调用
    /// [`Self::commit_file_hash`] 发布已写回的结果；只有经
    /// [`Self::set_hash_after_download`] 开启自动哈希的宿主才会产生结果。
    pub(crate) fn take_file_hash_rx(&mut self) -> Option<mpsc::UnboundedReceiver<FileHashOutcome>> {
        self.file_hash_rx.take()
    }

    /// 下载完成后自动计算哈希（config `hash_after_download` + `hash_algorithm`）；
    /// `None` = 关闭。已带哈希记录（如校验和校验通过）的任务不再重复计算。
    pub fn set_hash_after_download(&mut self, algorithm: Option<crate::file_hash::HashAlgorithm>) {
        self.hash_after_download = algorithm;
    }

    /// 已完成任务落盘文件的哈希（`daemon.task.hash` 与下载完成后自动计算共用）：资格校验与
    /// 登记在 actor 内完成（只读 DB，不碰磁盘），返回的 future 先排队等文件哈希闸门（同时
    /// 只读一个文件；排队期间被取消即放弃），在 actor 外完成读盘、身份复核与写回。结果交
    /// 回 actor 由 [`Self::commit_file_hash`] 发布。同一任务同时只跑一个，
    /// 删除 / 重新下载任务或引擎关停时取消。只支持单个常规文件：多产物、目录或磁盘文件
    /// 不存在时返回 `NotEligible`。
    /// 核对时不复用旧摘要：文件内容可能从上次计算后就已在应用外变更。
    pub async fn file_hash_future(
        &self,
        task_id: &str,
        algorithm: crate::file_hash::HashAlgorithm,
        expected_hex: Option<&str>,
    ) -> Result<impl Future<Output = FileHashOutcome> + Send + use<>, crate::file_hash::FileHashError>
    {
        use crate::download_manager::FileHashOutcome;
        use crate::file_hash::{FileHashError, hash_spec, hash_verified_file};

        let expected_hash = expected_hex
            .map(|expected| {
                let expected = expected.trim();
                if expected.len() != algorithm.hex_len()
                    || !expected.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err(FileHashError::InvalidExpectedHash(algorithm.hex_len()));
                }
                Ok(hash_spec(algorithm, &expected.to_ascii_lowercase()))
            })
            .transpose()?;

        let task = self
            .db
            .load_task_by_id(task_id)
            .await
            .map_err(|error| FileHashError::Failed(format!("{error:#}")))?
            .ok_or(FileHashError::NotFound)?;
        if task.status != 3 || task.file_missing || task.is_directory {
            return Err(FileHashError::NotEligible);
        }
        if self.runs.is_active(task_id) || self.bt_move_running(task_id) {
            return Err(FileHashError::Busy);
        }
        // A matching digest for the primary file says nothing about other
        // outputs, including outputs no longer present on disk.
        if self
            .db
            .has_other_task_artifacts(task_id, &task.file_name)
            .await
            .map_err(|error| FileHashError::Failed(format!("{error:#}")))?
        {
            return Err(FileHashError::NotEligible);
        }
        let path =
            task_target_path(&task.save_dir, &task.file_name).ok_or(FileHashError::NotEligible)?;
        let guard = self
            .file_hash_jobs
            .begin(task_id)
            .ok_or(FileHashError::Busy)?;
        let gate = self.file_hash_gate.clone();
        let db = self.db.clone();
        #[cfg(feature = "plugins")]
        let completion_hooks = self.db.completion_hook_outputs.clone();
        let local_work = std::sync::Arc::new(crate::transfer_activity::LocalWorkGuard::new(
            self.sink.clone(),
        ));
        let mut outcome = FileHashOutcome {
            task_id: task.task_id,
            completed_at: task.completed_at,
            save_dir: task.save_dir,
            file_name: task.file_name,
            expected_hash,
            guard,
            result: Err(FileHashError::Cancelled),
        };
        Ok(async move {
            let token = outcome.guard.token();
            // Queue behind writers without holding the global hash permit.
            #[cfg(feature = "plugins")]
            tokio::select! {
                () = token.cancelled() => return outcome,
                () = completion_hooks.wait_for(&path) => {}
            }
            // onDone may have registered a companion while the primary was leased.
            #[cfg(feature = "plugins")]
            match db
                .has_other_task_artifacts(&outcome.task_id, &outcome.file_name)
                .await
            {
                Ok(false) => {}
                Ok(true) => {
                    outcome.result = Err(FileHashError::NotEligible);
                    return outcome;
                }
                Err(error) => {
                    outcome.result = Err(FileHashError::Failed(format!("{error:#}")));
                    return outcome;
                }
            }
            let _permit = tokio::select! {
                permit = gate.acquire_owned() => match permit {
                    Ok(permit) => permit,
                    Err(_) => return outcome, // 闸门关闭即引擎拆除。
                },
                () = token.cancelled() => return outcome,
            };
            log_info!(
                "[manager] file hash started: task={} algorithm={}",
                outcome.task_id,
                algorithm.as_str()
            );
            // NTFS 在写句柄关闭后才补写修改时间：刚下完的文件会被误判为已变化，重算一次。
            let mut retried = !cfg!(windows);
            outcome.result = loop {
                let worker_token = token.clone();
                let worker_path = path.clone();
                let worker_guard = local_work.clone();
                let joined = tokio::task::spawn_blocking(move || {
                    let _local_work = worker_guard;
                    hash_verified_file(&worker_path, algorithm, || worker_token.is_cancelled())
                })
                .await;
                let result = match joined {
                    Ok(_) if token.is_cancelled() => Err(FileHashError::Cancelled),
                    Ok(Ok((hex, verified))) => {
                        let spec = hash_spec(algorithm, &hex);
                        outcome
                            .persist(&db, path.clone(), &spec, verified)
                            .await
                            .map(|()| spec)
                    }
                    Ok(Err(error)) => Err(error),
                    Err(error) => Err(FileHashError::Failed(format!(
                        "hash worker failed: {error}"
                    ))),
                };
                match result {
                    Err(FileHashError::Stale) if !retried => retried = true,
                    // 重算时文件已被改名或删除：仍按「已变化」报告。
                    Err(FileHashError::NotEligible) if cfg!(windows) && retried => {
                        break Err(FileHashError::Stale);
                    }
                    result => break result,
                }
            };
            if let Err(error) = &outcome.result {
                log_info!(
                    "[manager] file hash ended: task={} {}",
                    outcome.task_id,
                    error
                );
            }
            outcome
        })
    }

    /// 在宿主 actor 中发布已经写回的结果；若完成记录已变更，则不发布旧结果。
    /// 如有期望哈希，仅用于本次核对，不修改下载校验和。
    ///
    /// [`FileHashError::Stale`]: crate::file_hash::FileHashError::Stale
    pub async fn commit_file_hash(
        &self,
        outcome: FileHashOutcome,
    ) -> Result<crate::file_hash::FileHashResult, crate::file_hash::FileHashError> {
        use crate::file_hash::{FileHashError, FileHashResult};

        let FileHashOutcome {
            task_id,
            completed_at,
            save_dir,
            file_name,
            expected_hash,
            guard,
            result,
        } = outcome;
        let spec = result?;
        if guard.token().is_cancelled() {
            return Err(FileHashError::Cancelled);
        }
        log_info!("[manager] file hash recorded: task={} {}", task_id, spec);
        match self.db.load_task_by_id(&task_id).await {
            Ok(Some(task))
                if task.status == 3
                    && !task.file_missing
                    && task.completed_at == completed_at
                    && task.save_dir == save_dir
                    && task.file_name == file_name
                    && task.file_hash == spec =>
            {
                self.sink.emit(EngineEvent::TaskChanged(Box::new(task)));
            }
            Ok(_) => return Err(FileHashError::Stale),
            Err(error) => log_warn!(
                "[manager] file hash {}: recorded but reloading the task failed: {:#}",
                task_id,
                error
            ),
        }
        let matches = expected_hash.map(|expected| spec == expected);
        Ok(FileHashResult {
            file_hash: spec,
            matches,
        })
    }

    /// 下载完成后自动计算哈希：登记作业后排队等闸门，结果经 `file_hash_tx` 回流宿主
    /// actor。已在手动计算的任务直接跳过；目录产物在读盘线程里判定为 `NotEligible`。
    pub(super) async fn spawn_auto_file_hash(
        &self,
        task_id: &str,
        algorithm: crate::file_hash::HashAlgorithm,
        source_mark: Option<tokio::task::JoinHandle<()>>,
    ) {
        use crate::file_hash::FileHashError;

        let job = match self.file_hash_future(task_id, algorithm, None).await {
            Ok(job) => job,
            Err(FileHashError::NotEligible | FileHashError::Busy) => return,
            Err(error) => {
                log_warn!("[manager] auto file hash {}: {}", task_id, error);
                return;
            }
        };
        let tx = self.file_hash_tx.clone();
        tokio::spawn(async move {
            if let Some(mark) = source_mark
                && let Err(error) = mark.await
            {
                tracing::warn!(%error, "Could not finish download source marking before hashing");
            }
            if tx.send(job.await).is_err() {
                tracing::debug!("auto file hash receiver closed before commit");
            }
        });
    }
}
