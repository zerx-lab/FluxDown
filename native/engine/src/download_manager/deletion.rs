//! 删除任务：单个、批量、文件清理与失败回收。

use super::DownloadManager;
use super::create::file_owned_by_others;
use super::download_temp_path;
use super::http_family::ChecksumClaim;
use super::http_family::ChecksumPartial;
use super::http_family::check_checksum_partial;
use super::http_family::finish_checksum_claim;
use super::is_bt_url;
use super::lock_reserved;
use super::run_registry::StopIntent;
#[cfg(feature = "bt")]
use crate::bt_downloader;
#[cfg(feature = "bt")]
use crate::bt_downloader::SharedBtSession;
use crate::db::Db;
use crate::db::DeletionFileOwners;
use crate::downloader;
use crate::error::DbError;
use crate::events::EngineEvent;
use crate::job::FrameSource;
use crate::job::ProgressUpdate;
use crate::logger::log_info;
use crate::model::FileClearState;
use crate::model::MAIN_QUEUE_ID;
use crate::model::is_builtin_queue;
use crate::path_guard::is_safe_file_name;
use futures_util::StreamExt;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::OwnedMutexGuard;
use tokio::sync::Semaphore;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::downloader::outcome::WorkerOutcome;

pub(super) async fn wait_for_download_exit(
    handle: &mut JoinHandle<()>,
    deadline: tokio::time::Instant,
    operation: &'static str,
) -> bool {
    match tokio::time::timeout_at(deadline, &mut *handle).await {
        Ok(Ok(())) => false,
        Ok(Err(error)) => {
            if error.is_cancelled() {
                tracing::debug!(operation, "download worker cancelled");
            } else {
                crate::logger::report_error("download-manager", operation, &error);
            }
            false
        }
        Err(error) => {
            crate::logger::report_warning("download-manager", operation, &error);
            true
        }
    }
}

/// 文件丢失自动清理批次上限：`missing_cleanup_tx` 容量只有 8，一次投递几万
/// 个 id 会让宿主 actor 在一个命令周期里删空整张表。分块投递让删除按轮摊开。
pub(super) const MISSING_CLEANUP_BATCH: usize = 500;

/// 「删除任务并删除文件」/「重新下载」是否可以删除 `save_dir/file_name`
/// 指向的最终产物。
///
/// 所有协议的最终文件都在**完成期**才由 temp/staging rename 产生，而
/// `file_name` 的 dedup 改名落库时机是：非 BT 在启动序幕
/// （`finalize_start_file_name`），BT 更晚、在完成期
/// （`bt_downloader::compute_completion_layout`）。因此未完成任务的
/// `save_dir/file_name` 要么不存在，要么指向**别的来源**的同名文件。
/// 典型误删场景：下载完成 A → 删任务保留文件 → 同链接重新添加为稍后
/// 下载（从未启动，`file_name` 未 dedup）→「删除任务和文件」删掉的是
/// 早前的成品 A。只有完成（status=3）的任务才认领最终路径。
pub(super) fn task_owns_final_file(status: i32) -> bool {
    status == 3
}

/// A completed task's old basename may already be in use by another download.
pub(super) fn owns_main_partial(
    task: &crate::db::DeletionTask,
    claim: Option<&ChecksumClaim>,
) -> bool {
    !task_owns_final_file(task.status)
        && (claim.is_some()
            || task.downloaded_bytes > 0
            || task.has_checkpoint
            || task
                .http_partial_name
                .strip_suffix(crate::path_guard::TEMP_EXT)
                == Some(task.file_name.as_str()))
}

/// The base name is the spelling registered by ordinary downloads for both
/// their final file and its temporary sibling.
pub(super) fn cleanup_base_name(name: &str) -> &str {
    name.strip_suffix(crate::path_guard::TEMP_EXT)
        .unwrap_or(name)
}

/// 不看地址：插件把网页解析成 HLS / DASH 时，库里仍是网页地址，插件也可能已卸载。
/// 登记过 HTTP 残片的是普通下载，不会转封装。
fn may_leave_mux_temps(task: &crate::db::DeletionTask) -> bool {
    task.status != 3 && task.http_partial_name.is_empty()
}

/// 删除任务已登记的衍生产物文件（插件 onDone 经 `flux.task.recordArtifact`
/// 登记，如转码 mp4）。仅在「删除任务并删除文件」时调用；文件名经
/// `is_safe_file_name` 二次校验后限定在 `save_dir` 内 best-effort 删除，
/// 同时是其它任务（`exclude` 之外）`file_name` 的名字跳过。
pub(super) async fn delete_task_artifact_files(
    db: &crate::db::Db,
    names: Vec<String>,
    save_dir: &str,
    exclude: &[String],
) -> Result<(), crate::error::DownloadError> {
    let mut first_error = None;
    for name in names {
        if is_safe_file_name(&name)
            && !file_owned_by_others(db, save_dir, &name, exclude).await
            && let Err(error) = tokio::fs::remove_file(PathBuf::from(save_dir).join(&name)).await
            && !path_is_absent(&error)
        {
            crate::logger::report_warning("download-manager", "remove task artifacts", &error);
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
    }
    if let Some(error) = first_error {
        Err(error.into())
    } else {
        Ok(())
    }
}

/// 删除一个任务时等下载停下的总上限：等 worker 退出与等完成后的清理共用。
const DELETE_HANDLE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// 同上，用于整批删除。
const BATCH_DELETE_HANDLE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// 批量删除中单个任务磁盘清理的上限：挂死的网络盘不能让整批永远卡在 actor 上，
/// 超时的任务按清理失败保留。
pub(super) const DELETE_FILE_CLEANUP_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);

/// 批量删除同时清理磁盘文件的任务数。
pub(super) const DELETE_FILE_CONCURRENCY: usize = 64;

/// [`DownloadManager::delete_tasks_batch`] 的结果。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct BatchDeleteOutcome {
    /// 已删除记录的任务数。
    pub deleted: usize,
    /// 文件清理失败而保留的任务数。
    pub failed: usize,
    /// 未满足未完成任务清理条件而跳过的任务数。
    pub skipped: usize,
    /// 保留的任务里至少有一个是因为文件正被其他程序占用。
    pub files_in_use: bool,
    /// Shared outputs that could not be cleaned up after deleting their last records.
    pub shared_outputs_failed: usize,
}

/// [`DownloadManager::delete_task`] 没有删除任务的原因；任务记录一律原样保留，可重试。
#[derive(Debug, thiserror::Error)]
pub enum DeleteTaskError {
    /// 磁盘文件或 BT 会话条目清理失败（文件被占用、无权限、磁盘不可用等）。
    #[error("task files could not be removed: {0}")]
    Cleanup(crate::error::DownloadError),
    /// 读取或删除任务记录失败。
    #[error("task record could not be deleted: {0}")]
    Record(crate::error::DownloadError),
}

/// 文件正被其他程序占用：Windows 共享 / 锁冲突（`ERROR_SHARING_VIOLATION` = 32、
/// `ERROR_LOCK_VIOLATION` = 33，std 不归类），Unix `EBUSY` / `ETXTBSY`。
pub(super) fn is_file_in_use_error(error: &crate::error::DownloadError) -> bool {
    let crate::error::DownloadError::Io(error) = error else {
        return false;
    };
    if matches!(
        error.kind(),
        std::io::ErrorKind::ResourceBusy | std::io::ErrorKind::ExecutableFileBusy
    ) {
        return true;
    }
    cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BatchDeleteMode {
    /// No named paths belong to this record (e.g. cleared output history).
    Records,
    /// Keep published files and clean only partials attributed to the task.
    KeepOutputs,
    Files,
    Unfinished,
}

#[cfg(feature = "bt")]
pub(super) fn flat_deletion_journal(
    flat: Option<bt_downloader::FlatCompletionPaths>,
    cleanup_stage: bool,
) -> Result<Option<bt_downloader::FlatCompletionPaths>, crate::error::DbError> {
    if cleanup_stage {
        return Ok(flat);
    }
    if flat
        .as_ref()
        .is_some_and(bt_downloader::FlatCompletionPaths::deletion_pending)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "finish the interrupted file deletion before removing the task record",
        )
        .into());
    }
    Ok(None)
}

/// 批量删除中单个任务要清理的磁盘文件；在 actor 上按整批预读的库内事实算好，
/// spawn 之后无需再访问 manager。
pub(super) struct DeleteFiles {
    pub(super) save_dir: String,
    pub(super) file_name: String,
    /// 任务确实使用过当前路径，且没有其他保留任务登记同名路径。
    pub(super) owns_partial: bool,
    recording_proofs: [RecordingPartial; 2],
    pub(super) checksum_claim: Option<ChecksumClaim>,
    is_bt: bool,
    /// 可能留有 HLS / DASH 转封装的半成品。
    mux_temps: bool,
    #[cfg(feature = "bt")]
    cleanup_bt_stage: bool,
    #[cfg(feature = "bt")]
    flat_deletion: Result<
        Option<(
            bt_downloader::FlatCompletionPaths,
            bt_downloader::FlatDeletionDisposition,
        )>,
        crate::error::DbError,
    >,
    mode: BatchDeleteMode,
    /// 最终产物归本任务所有（已完成、未被批外任务登记、非「采纳」既有文件）。
    pub(super) owns_final: bool,
    /// 最终产物是目录时，里面还有其他任务的保存目录：整个目录都不能删。
    holds_other_tasks: bool,
    pub(super) audio_paths: [Option<PathBuf>; 2],
    /// 随任务删除的衍生产物（已排除批外任务登记的同名文件）。
    pub(super) artifacts: Vec<PathBuf>,
}

pub(super) struct BatchDeletePlan {
    pub(super) files: HashMap<String, DeleteFiles>,
    owners: DeletionFileOwners,
}

pub(super) struct BatchDeleteClaims {
    owners: DeletionFileOwners,
    reused: Vec<(String, String, String)>,
}

pub(super) struct DeferredDeleteOutputs {
    save_dir: String,
    names: Vec<(String, DeferredDeleteFile)>,
}

#[derive(Default, PartialEq, Eq)]
pub(super) enum RecordingPartial {
    #[default]
    Ordinary,
    Unverified,
    Verified(Box<crate::recording::store::Proof>),
}

impl RecordingPartial {
    pub(super) fn blocks_move(task: &crate::db::DeletionTask) -> bool {
        Self::for_task(task)
            .iter()
            .any(|track| *track != Self::Ordinary)
    }

    fn for_task(task: &crate::db::DeletionTask) -> [Self; 2] {
        let proof = |raw: Option<&str>, prefix: &str, required: bool| {
            let Some(raw) = raw.filter(|s| {
                s.splitn(4, ':')
                    .nth(3)
                    .is_some_and(|tag| tag.starts_with("live"))
            }) else {
                return if required {
                    Self::Unverified
                } else {
                    Self::Ordinary
                };
            };
            let key = format!("{prefix}{}", task.task_id);
            crate::recording::store::committed_proof(&task.task_id, &key, raw)
                .map_or(Self::Unverified, |proof| Self::Verified(Box::new(proof)))
        };
        let main = proof(task.main_resume.as_deref(), "hls_resume_", task.record_flv);
        let audio = proof(
            task.audio_resume.as_deref(),
            "hls_audio_resume_",
            main != Self::Ordinary,
        );
        [main, audio]
    }

    /// `read_until` 见 [`recording_read_deadline`]；`None` 时不读内容。
    async fn matches(
        &self,
        path: &Path,
        read_until: Option<std::time::Instant>,
    ) -> Result<bool, crate::error::DownloadError> {
        match self {
            Self::Ordinary => Ok(true),
            Self::Unverified => Ok(false),
            Self::Verified(proof) => proof.allows_removal(path, read_until).await,
        }
    }
}

/// 编号变过的录制文件要读内容确认归属，最迟读到什么时候。比清理期限早一点停下，
/// 才来得及报出原因，而不是笼统的超时。
fn recording_read_deadline(cleanup: Option<tokio::time::Instant>) -> std::time::Instant {
    const REPORT_MARGIN: std::time::Duration = std::time::Duration::from_secs(2);
    let deadline =
        cleanup.unwrap_or_else(|| tokio::time::Instant::now() + DELETE_FILE_CLEANUP_TIMEOUT);
    deadline
        .checked_sub(REPORT_MARGIN)
        .unwrap_or(deadline)
        .into_std()
}

#[derive(Default)]
pub(super) struct DeferredDeleteFile {
    recording: RecordingPartial,
    allow_directory: bool,
    partial: bool,
    checksum_claim: Option<ChecksumClaim>,
}

/// 一个被删任务的清理作业。
pub(super) struct DeleteCleanup {
    claims: Option<Arc<BatchDeleteClaims>>,
    task_id: String,
    /// `None` = 库里已无此任务，不清盘。
    files: Option<DeleteFiles>,
    publication: Option<Arc<OwnedMutexGuard<()>>>,
    #[cfg(feature = "bt")]
    db: Db,
    #[cfg(feature = "bt")]
    bt_session: Option<Arc<SharedBtSession>>,
    file_permits: Arc<Semaphore>,
}

/// 按停写后读取的清理计划移除文件。
pub(super) async fn run_delete_cleanup(
    job: DeleteCleanup,
) -> Result<Option<DeferredDeleteOutputs>, crate::error::DownloadError> {
    let DeleteCleanup {
        claims,
        task_id,
        files,
        publication,
        #[cfg(feature = "bt")]
        db,
        #[cfg(feature = "bt")]
        bt_session,
        file_permits,
    } = job;
    let Some(mut files) = files else {
        return Ok(None);
    };
    files.refuse_shared_directory().await?;
    let deferred = if let (Some(claims), BatchDeleteMode::Files) = (&claims, files.mode) {
        tokio::time::timeout(
            DELETE_FILE_CLEANUP_TIMEOUT,
            defer_shared_outputs(&mut files, claims, std::slice::from_ref(&task_id)),
        )
        .await
        .map_err(|error| {
            crate::error::DownloadError::Other(format!(
                "checking shared outputs for deleted task {task_id}: {error}"
            ))
        })??
    } else {
        Vec::new()
    };
    #[cfg(feature = "bt")]
    let (flat_deletion, files) = {
        let mut files = files;
        let flat_deletion = std::mem::replace(&mut files.flat_deletion, Ok(None))?;
        files.cleanup_bt_stage &= flat_deletion.is_none();
        (flat_deletion, files)
    };
    #[cfg(feature = "bt")]
    if files.is_bt {
        remove_from_bt_session(&task_id, bt_session.as_deref(), false).await?;
    }
    if files.mode == BatchDeleteMode::Records {
        return Ok(None);
    }
    let deferred = (!deferred.is_empty()).then(|| DeferredDeleteOutputs {
        save_dir: files.save_dir.clone(),
        names: deferred,
    });
    let id = task_id.clone();
    run_batch_file_cleanup(
        &task_id,
        publication,
        file_permits,
        move |deadline| async move {
            #[cfg(feature = "bt")]
            if let Some((paths, disposition)) = flat_deletion {
                paths
                    .cleanup_for_deletion(&db, &id, &files.save_dir, disposition)
                    .await?;
            }
            remove_deleted_task_files(&id, &files, Some(deadline)).await
        },
    )
    .await?;
    Ok(deferred)
}

pub(super) async fn run_batch_file_cleanup<F>(
    task_id: &str,
    publication: Option<Arc<OwnedMutexGuard<()>>>,
    file_permits: Arc<Semaphore>,
    cleanup: impl FnOnce(tokio::time::Instant) -> F,
) -> Result<(), crate::error::DownloadError>
where
    F: Future<Output = Result<(), crate::error::DownloadError>> + Send + 'static,
{
    // A slow unlink keeps its permit after timing out. Other tasks must not
    // wait forever for permits taken by those detached workers.
    let permit = tokio::time::timeout(DELETE_FILE_CLEANUP_TIMEOUT, file_permits.acquire_owned())
        .await
        .map_err(|error| {
            crate::error::DownloadError::Other(format!(
                "waiting for file cleanup slot for deleted task {task_id}: {error}"
            ))
        })?
        .map_err(|error| {
            crate::error::DownloadError::Other(format!("file cleanup semaphore closed: {error}"))
        })?;
    let deadline = tokio::time::Instant::now() + DELETE_FILE_CLEANUP_TIMEOUT;
    let cleanup = cleanup(deadline);
    await_batch_file_cleanup(task_id, publication, deadline, async move {
        let _permit = permit;
        cleanup.await
    })
    .await
}

pub(super) fn cleanup_relative_name<'a>(dir: &Path, path: &'a Path) -> std::io::Result<&'a str> {
    path.strip_prefix(dir)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "cleanup path {} is not a UTF-8 name relative to {}",
                    path.display(),
                    dir.display()
                ),
            )
        })
}

/// Keep shared paths out of workers that run before the record transaction commits.
pub(super) async fn defer_shared_outputs(
    files: &mut DeleteFiles,
    claims: &BatchDeleteClaims,
    own_id: &[String],
) -> std::io::Result<Vec<(String, DeferredDeleteFile)>> {
    let owners = claims.owners.get(&files.save_dir);
    let other_claim = |name: &str| {
        owners
            .and_then(|names| names.get(name))
            .is_some_and(|ids| ids.iter().any(|id| !own_id.contains(id)))
    };
    let dir = Path::new(&files.save_dir);
    let mut deferred = Vec::new();
    #[cfg(feature = "bt")]
    if let Ok(Some((_, bt_downloader::FlatDeletionDisposition::Files(names)))) =
        &mut files.flat_deletion
    {
        for name in std::mem::take(names) {
            if !other_claim(&name)
                && !crate::publication::linked_path_in(&claims.reused, &dir.join(&name), own_id)
                    .await
            {
                names.insert(name);
            }
        }
    }
    if files.owns_final
        && (other_claim(&files.file_name)
            || crate::publication::linked_path_in(
                &claims.reused,
                &dir.join(&files.file_name),
                own_id,
            )
            .await)
    {
        files.owns_final = false;
        deferred.push((
            files.file_name.clone(),
            DeferredDeleteFile {
                allow_directory: files.is_bt,
                ..Default::default()
            },
        ));
    }
    if files.owns_partial {
        let path = download_temp_path(&files.save_dir, &files.file_name);
        let name = cleanup_relative_name(dir, &path)?;
        if other_claim(&files.file_name)
            || other_claim(name)
            || crate::publication::linked_path_in(&claims.reused, &path, own_id).await
        {
            deferred.push((
                name.to_owned(),
                DeferredDeleteFile {
                    partial: true,
                    recording: std::mem::take(&mut files.recording_proofs[0]),
                    checksum_claim: files.checksum_claim.take(),
                    ..Default::default()
                },
            ));
            files.owns_partial = false;
        }
    }
    if let Some(path) = &files.audio_paths[0] {
        let name = cleanup_relative_name(dir, path)?;
        if other_claim(name)
            || other_claim(cleanup_base_name(name))
            || crate::publication::linked_path_in(&claims.reused, path, own_id).await
        {
            deferred.push((
                name.to_owned(),
                DeferredDeleteFile {
                    partial: true,
                    recording: std::mem::take(&mut files.recording_proofs[1]),
                    ..Default::default()
                },
            ));
            files.audio_paths[0] = None;
        }
    }
    if let Some(path) = &files.audio_paths[1] {
        let name = cleanup_relative_name(dir, path)?;
        if other_claim(name)
            || crate::publication::linked_path_in(&claims.reused, path, own_id).await
        {
            deferred.push((name.to_owned(), DeferredDeleteFile::default()));
            files.audio_paths[1] = None;
        }
    }
    let mut index = 0;
    while let Some(path) = files.artifacts.get(index) {
        let name = cleanup_relative_name(dir, path)?;
        if other_claim(name)
            || crate::publication::linked_path_in(&claims.reused, path, own_id).await
        {
            deferred.push((name.to_owned(), DeferredDeleteFile::default()));
            files.artifacts.swap_remove(index);
        } else {
            index += 1;
        }
    }
    Ok(deferred)
}

pub(super) async fn unlink_batch_output(
    path: &Path,
    allow_directory: bool,
    deadline: tokio::time::Instant,
) -> Result<(), crate::error::DownloadError> {
    let is_directory = allow_directory
        && tokio::fs::metadata(path)
            .await
            .is_ok_and(|meta| meta.is_dir());
    if tokio::time::Instant::now() >= deadline {
        return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
    }
    let result = if is_directory {
        tokio::fs::remove_dir_all(path).await
    } else {
        tokio::fs::remove_file(path).await
    };
    match result {
        Err(error) if !path_is_absent(&error) => Err(error.into()),
        _ => Ok(()),
    }
}

pub(super) async fn await_batch_file_cleanup(
    task_id: &str,
    publication: Option<Arc<OwnedMutexGuard<()>>>,
    deadline: tokio::time::Instant,
    cleanup: impl Future<Output = Result<(), crate::error::DownloadError>> + Send + 'static,
) -> Result<(), crate::error::DownloadError> {
    // Dropping a Tokio filesystem future does not stop its blocking syscall.
    // Detach the cleanup on timeout so any running unlink retains the guard
    // (and its concurrency permit) without blocking the actor.
    let worker = tokio::spawn(async move {
        let _publication = publication;
        cleanup.await
    });
    match tokio::time::timeout_at(deadline, worker).await {
        Ok(result) => result.map_err(|error| {
            crate::error::DownloadError::Other(format!(
                "file cleanup worker for deleted task {task_id}: {error}"
            ))
        })?,
        Err(elapsed) => Err(crate::error::DownloadError::Other(format!(
            "removing files of deleted task {task_id}: {elapsed}"
        ))),
    }
}

pub(super) async fn protect_reused_outputs(db: &Db, files: &mut DeleteFiles, exclude: &[String]) {
    if files.mode != BatchDeleteMode::Files {
        return;
    }
    let primary = Path::new(&files.save_dir).join(&files.file_name);
    if files.owns_final && crate::publication::is_linked_path(db, &primary, exclude).await {
        files.owns_final = false;
    }
    let mut index = 0;
    while let Some(path) = files.artifacts.get(index) {
        if crate::publication::is_linked_path(db, path, exclude).await {
            files.artifacts.swap_remove(index);
        } else {
            index += 1;
        }
    }
    for path in &mut files.audio_paths {
        if let Some(output) = path.as_ref()
            && crate::publication::is_linked_path(db, output, exclude).await
        {
            *path = None;
        }
    }
}

#[cfg(feature = "bt")]
/// 把 BT 任务移出 librqbit 会话（会话持久化与可选的文件一并清理）。句柄尚未落位
/// （磁力解析中 / 重新做种校验中）时登记待删，由落位方清理。
pub(super) async fn remove_from_bt_session(
    task_id: &str,
    bt_session: Option<&SharedBtSession>,
    delete_files: bool,
) -> Result<(), crate::error::DownloadError> {
    let Some(bt) = bt_session else {
        return Ok(());
    };
    // 边车等记录删掉后再清：文件没删成时任务还在，续种要靠它找到改过名的文件。
    if !bt.remove_torrent(task_id, delete_files).await? {
        bt.register_pending_delete(task_id, delete_files).await;
        // 二次检查（同单任务删除路径）：miss 与 pending 写入之间句柄可能落位，
        // 消费自己的 pending 走正常删除，防幽灵做种条目。
        if bt.cached_handle(task_id).await.is_some()
            && let Some(pending_delete_files) = bt.take_pending_delete(task_id).await
            && !bt.remove_torrent(task_id, pending_delete_files).await?
        {
            tracing::debug!("late BT handle already removed");
        }
    }
    Ok(())
}

/// 这次删除碰到的路径不可能指向已有文件：缺失，或名字本身非法 / 组件超长
/// （`InvalidFilename`）。失败任务从未写出文件，但 `remove_file` 对这类路径
/// 不返回 `NotFound`；当成清理失败会留下任务记录。权限、占用、目录冲突仍是
/// 真实清理失败。
pub(super) fn path_is_absent(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidFilename
    )
}

/// 记录首个「路径并非不存在」的清理错误（其余只记日志），清理继续进行。
pub(super) fn keep_first_cleanup_error(
    first: &mut Option<std::io::Error>,
    result: std::io::Result<()>,
) {
    if let Err(error) = result
        && !path_is_absent(&error)
    {
        crate::logger::report_warning("download-manager", "remove task files", &error);
        if first.is_none() {
            *first = Some(error);
        }
    }
}

/// 删除一个被删任务的磁盘文件：BT 的最终产物与 staging 目录；其余协议的临时文件、
/// 独立音轨与最终产物；以及登记的衍生产物。
pub(super) async fn remove_deleted_task_files(
    task_id: &str,
    files: &DeleteFiles,
    deadline: Option<tokio::time::Instant>,
) -> Result<(), crate::error::DownloadError> {
    let check_deadline = || {
        if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
            return Err(crate::error::DownloadError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "file cleanup deadline elapsed",
            )));
        }
        Ok(())
    };
    let mut first_error = None;
    // 只删记录时不读内容：确认不了归属的文件留在盘上。
    let read_until = matches!(
        files.mode,
        BatchDeleteMode::Files | BatchDeleteMode::Unfinished
    )
    .then(|| recording_read_deadline(deadline));
    // 先确认独立音轨，再删任何文件：确认不了时整个录制原样保留。
    let owns_audio_partial = match &files.audio_paths[0] {
        Some(audio) if !files.is_bt => files.recording_proofs[1].matches(audio, read_until).await?,
        _ => false,
    };
    if !files.is_bt {
        check_deadline()?;
        downloader::clean_http_restart_for_task(Path::new(&files.save_dir), task_id).await;
        if files.mux_temps {
            crate::media_output::clean_temps(Path::new(&files.save_dir), task_id).await;
        }
    }
    let path = PathBuf::from(&files.save_dir).join(&files.file_name);
    let removes_final = files.owns_final && is_safe_file_name(&files.file_name);
    if files.is_bt {
        // 跨会话（重启后句柄不在会话里）时 librqbit 删不到最终产物，这里按路径兜底。
        if removes_final {
            let is_dir = tokio::fs::metadata(&path)
                .await
                .is_ok_and(|meta| meta.is_dir());
            check_deadline()?;
            let result = if is_dir {
                tokio::fs::remove_dir_all(&path).await
            } else {
                tokio::fs::remove_file(&path).await
            };
            keep_first_cleanup_error(&mut first_error, result);
        }
        #[cfg(feature = "bt")]
        if files.cleanup_bt_stage {
            let stage_dir = bt_downloader::bt_stage_dir(&files.save_dir, task_id);
            check_deadline()?;
            keep_first_cleanup_error(
                &mut first_error,
                tokio::fs::remove_dir_all(&stage_dir).await,
            );
        }
    } else {
        if files.owns_partial && is_safe_file_name(&files.file_name) {
            let temp_path = download_temp_path(&files.save_dir, &files.file_name);
            // A live checksum claim overrides any persisted checkpoint: the object at
            // a retained name may have been replaced since this download stopped.
            let owned = partial_owned_for_cleanup(files.checksum_claim.as_ref(), &temp_path)
                .await?
                && files.recording_proofs[0]
                    .matches(&temp_path, read_until)
                    .await?;
            if owned {
                check_deadline()?;
                keep_first_cleanup_error(
                    &mut first_error,
                    tokio::fs::remove_file(&temp_path).await,
                );
            }
        }
        if removes_final {
            check_deadline()?;
            keep_first_cleanup_error(&mut first_error, tokio::fs::remove_file(&path).await);
        }
        for (index, path) in files.audio_paths.iter().enumerate() {
            let Some(audio) = path else { continue };
            if index == 0 && !owns_audio_partial {
                continue;
            }
            check_deadline()?;
            keep_first_cleanup_error(&mut first_error, tokio::fs::remove_file(audio).await);
        }
    }
    for artifact in &files.artifacts {
        check_deadline()?;
        keep_first_cleanup_error(&mut first_error, tokio::fs::remove_file(artifact).await);
    }
    match first_error {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

pub(super) async fn partial_owned_for_cleanup(
    claim: Option<&ChecksumClaim>,
    path: &Path,
) -> std::io::Result<bool> {
    if let Some(claim) = claim {
        finish_checksum_claim(claim, true).await?;
        check_checksum_partial(claim, path).await
    } else {
        Ok(true)
    }
}

impl DeleteTaskError {
    /// 清理失败是因为文件正被其他程序占用。
    #[must_use]
    pub fn is_file_in_use(&self) -> bool {
        matches!(self, Self::Cleanup(error) if is_file_in_use_error(error))
    }
}

impl DeleteFiles {
    /// 移出会话、删任何文件之前调用。
    async fn refuse_shared_directory(&self) -> Result<(), crate::error::DownloadError> {
        if !self.owns_final || !self.holds_other_tasks {
            return Ok(());
        }
        let path = Path::new(&self.save_dir).join(&self.file_name);
        if tokio::fs::metadata(&path)
            .await
            .is_ok_and(|meta| meta.is_dir())
        {
            return Err(crate::error::DownloadError::Other(format!(
                "{} also holds files of other tasks; delete those tasks first or keep the files",
                path.display()
            )));
        }
        Ok(())
    }
    pub(super) async fn overlaps_move(
        &self,
        db: &Db,
        task_id: &str,
        include_partials: bool,
    ) -> bool {
        if self.owns_final
            && db
                .is_bt_move_path(&Path::new(&self.save_dir).join(&self.file_name))
                .await
        {
            return true;
        }
        if include_partials {
            if self.owns_partial
                && db
                    .is_bt_move_path(&download_temp_path(&self.save_dir, &self.file_name))
                    .await
            {
                return true;
            }
            #[cfg(feature = "bt")]
            if self.is_bt
                && self.cleanup_bt_stage
                && db
                    .is_bt_move_path(&bt_downloader::bt_stage_dir(&self.save_dir, task_id))
                    .await
            {
                return true;
            }
        }
        #[cfg(not(feature = "bt"))]
        let _ = task_id;
        let [partial_audio, audio] = &self.audio_paths;
        for path in self
            .artifacts
            .iter()
            .chain(audio)
            .chain(partial_audio.iter().filter(|_| include_partials))
        {
            if db.is_bt_move_path(path).await {
                return true;
            }
        }
        false
    }
}

impl DeferredDeleteFile {
    fn merge(&mut self, other: Self) {
        self.allow_directory |= other.allow_directory;
        self.partial |= other.partial;
        if self.recording != other.recording {
            self.recording = RecordingPartial::Unverified;
        }
        if self.checksum_claim.is_none() {
            self.checksum_claim = other.checksum_claim;
        }
    }
}

impl DownloadManager {
    /// Take the receiver for file-missing auto-cleanup batches.
    /// The actor loop should select on this and delete the reported task
    /// records (config `file_missing_action` == `"delete"`). 宿主不取时
    /// 通道会被填满，扫描侧的 `try_send` 静默失败——行为安全。
    pub(crate) fn take_missing_cleanup_rx(&mut self) -> Option<mpsc::Receiver<Vec<String>>> {
        self.missing_cleanup_rx.take()
    }

    /// 任务记录已删除：在 [`Self::forget`] 之外，按任务 ID 记的其余内存状态也不再需要。
    pub(super) async fn forget_deleted(&mut self, task_id: &str) {
        self.runs.release(task_id);
        self.forget(task_id);
        self.edit_resumes.remove(task_id);
        self.forget_startup_resume(task_id).await;
        self.checksum_preludes.remove(task_id);
        self.replayable_requests.remove(task_id);
        self.hls_sessions.remove(task_id);
        self.browser_hosted_tasks.remove(task_id);
        self.scheduled_tasks.remove(task_id);
        #[cfg(feature = "plugins")]
        self.pending_failure_diagnostics.remove(task_id);
        #[cfg(feature = "bt")]
        {
            crate::bt_partfile::remove_sidecar(&crate::bt_partfile::sidecar_path(
                &self.app_data_dir,
                task_id,
            ));
            if let Some(bt) = &self.bt_session {
                bt.clear_web_seeds(task_id).await;
            }
        }
    }

    /// Update the "file deleted or moved" behavior (config
    /// `file_missing_action`): `true` = automatically delete the task record
    /// once the file-tracking scan finds the file gone (`"delete"`),
    /// `false` = keep the record and only flag it (`"keep"`, default).
    /// Takes effect from the next scan onwards; the scan already in flight
    /// keeps the value it was spawned with.
    pub fn set_missing_file_auto_delete(&mut self, on: bool) {
        self.missing_file_auto_delete = on;
    }

    /// Only the stopped task's own identity handoff can bypass a live reservation.
    fn partial_name_available_for_cleanup(
        &self,
        task: &crate::db::DeletionTask,
        claim: Option<&ChecksumClaim>,
    ) -> bool {
        let path = download_temp_path(&task.save_dir, &task.file_name);
        if !lock_reserved(&self.reserved_temp_paths).contains(&path) {
            return true;
        }
        claim.is_some_and(|claim| {
            matches!(
                &*claim.lock().unwrap_or_else(|error| error.into_inner()),
                ChecksumPartial::Reserved { reservation, .. }
                    | ChecksumPartial::PendingIdentity { reservation, .. }
                    if reservation.path == path
            )
        })
    }

    async fn audio_cleanup_paths(
        &self,
        task: &crate::db::DeletionTask,
        exclude: &[String],
        delete_outputs: bool,
    ) -> [Option<PathBuf>; 2] {
        let output_name = if delete_outputs {
            task.audio_output_name.as_str()
        } else {
            ""
        };
        let mut paths = [None, None];
        for (slot, name) in paths
            .iter_mut()
            .zip([task.audio_partial_name.as_str(), output_name])
        {
            if !is_safe_file_name(name)
                || (!delete_outputs && !name.ends_with(crate::path_guard::TEMP_EXT))
            {
                continue;
            }
            let base = cleanup_base_name(name);
            if !self.output_name_reserved(&task.save_dir, base)
                && !file_owned_by_others(&self.db, &task.save_dir, base, exclude).await
                && (base == name
                    || !file_owned_by_others(&self.db, &task.save_dir, name, exclude).await)
            {
                *slot = Some(Path::new(&task.save_dir).join(name));
            }
        }
        paths
    }

    pub(super) async fn await_primary_file_unlink(
        &mut self,
        task_id: &str,
        mut unlink: JoinHandle<(OwnedMutexGuard<()>, std::io::Result<()>)>,
        timeout: std::time::Duration,
    ) -> Result<(OwnedMutexGuard<()>, std::io::Result<()>), crate::error::DownloadError> {
        match tokio::time::timeout(timeout, &mut unlink).await {
            Ok(result) => result.map_err(|error| {
                crate::error::DownloadError::Other(format!("output unlink worker failed: {error}"))
            }),
            Err(elapsed) => {
                // Abort prevents queued work from starting. Reap running work without
                // stalling the actor or leaving its returned guard in the task's result.
                unlink.abort();
                self.pending_file_unlinks
                    .retain(|_, unlink| !unlink.is_finished());
                self.pending_file_unlinks.insert(
                    task_id.to_owned(),
                    tokio::spawn(async move { drop(unlink.await) }),
                );
                Err(crate::error::DownloadError::Other(format!(
                    "removing output of task {task_id}: {elapsed}"
                )))
            }
        }
    }

    pub(super) fn file_unlink_in_progress(&mut self, task_id: &str) -> bool {
        if self
            .pending_file_unlinks
            .get(task_id)
            .is_some_and(|unlink| !unlink.is_finished())
        {
            return true;
        }
        self.pending_file_unlinks.remove(task_id);
        false
    }

    /// 删任务事务提交后，只广播实际修改过回链的源和一次 badge 快照。
    pub(super) async fn broadcast_deleted_rss_sources(&mut self, sources: Vec<String>) {
        if sources.is_empty() {
            return;
        }
        for source_id in sources {
            self.rss.broadcast_items(&source_id, Vec::new()).await;
        }
        self.rss.broadcast_sources().await;
    }

    /// Delete a task record and its owned partials, optionally removing its published files.
    ///
    /// If the task is actively downloading, the cancellation token is triggered
    /// first and we **await** the spawned task's JoinHandle so that all
    /// network connections and file handles are released before deletion.
    ///
    /// # Errors
    ///
    /// 文件清理（含移出 BT 会话）或任务记录读写失败时返回 [`DeleteTaskError`]，任务记录保留
    /// （与 [`Self::delete_tasks_batch`] 对清理失败任务的处理一致），调用方据此提示用户。
    pub async fn delete_task(
        &mut self,
        task_id: &str,
        delete_files: bool,
    ) -> Result<(), DeleteTaskError> {
        let result = self.delete_task_inner(task_id, delete_files).await;
        if let Err(error) = &result {
            if let DeleteTaskError::Cleanup(
                reason @ crate::error::DownloadError::RecordingUnconfirmed(_),
            ) = error
            {
                self.warn_recording_kept(task_id, &reason.to_string()).await;
            }
            self.settle_undeleted_task(task_id).await;
        }
        result
    }

    /// worker 已停，放掉运行登记。成品已提交、回执还在排队的先留着：没删成时要靠它完成
    /// 其余收尾，删成了由 [`Self::forget_deleted`] 放掉。
    fn release_stopped_run(&mut self, task_id: &str) {
        if !self.committed_receipt_queued(task_id) {
            self.runs.release(task_id);
        }
    }

    /// 这一轮的成品已写成状态 3，回执还没处理。
    pub(super) fn committed_receipt_queued(&mut self, task_id: &str) -> bool {
        self.runs.generation(task_id).is_some_and(|generation| {
            matches!(
                self.receipts.finished_mut(task_id, generation),
                Some(WorkerOutcome::Committed(_))
            )
        })
    }

    /// 删除半途失败而 worker 已停：任务不再运行也不在排队，库里却还是进行中，落回暂停后
    /// 才能继续下载或再次删除。仍在运行 / 收尾 / 排队 / 搬移 / 浏览器代管的不动。
    pub(super) async fn settle_undeleted_task(&mut self, task_id: &str) {
        if self.has_owner(task_id) {
            return;
        }
        self.release_limiter(task_id);
        if self.park_ownerless_row(task_id).await {
            self.sync_queue_occupancy();
        }
        #[cfg(feature = "bt")]
        self.settle_undeleted_seeder(task_id).await;
    }

    /// 没删成的做种任务已被移出会话：库里还写着做种中的话落成已停止，用户才能再次开始做种。
    #[cfg(feature = "bt")]
    async fn settle_undeleted_seeder(&mut self, task_id: &str) {
        // 重建期间由重建收尾接回。
        if self.bt_rebuild.is_some() {
            return;
        }
        let Some(bt) = self.bt_session.clone() else {
            return;
        };
        let task = match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) if task.status == 3 => task,
            Ok(_) => return,
            Err(error) => {
                crate::logger::report_error("download-manager", "load undeleted seeder", &error);
                return;
            }
        };
        // 记录还在，待删标记已经过时；留着会吃掉下一次续种。
        if bt.take_pending_delete(task_id).await.is_some() {
            tracing::debug!(task_id, "withdrew pending BT deletion");
        }
        // 搬移没做完的本来就没有挂载：做完后由搬移流程接回做种。
        if !super::bt_rebuild::wants_seeding(&task)
            || super::bt_rebuild::seeder_mounted(&bt, task_id).await
            || self.bt_move_pending(task_id).await
        {
            return;
        }
        let reason = crate::bt_seeding::SeedingStopReason::UserStopped;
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

    fn has_owner(&self, task_id: &str) -> bool {
        self.runs.is_active(task_id)
            || self.runs.is_stopping(task_id)
            || self.browser_hosted_tasks.contains_key(task_id)
            || self.queue.pending.iter().any(|q| q.task_id == task_id)
            || self.edit_jobs.is_running(task_id)
            || self.bt_move_running(task_id)
    }

    /// 没有任何一方在处理、库里却还是进行中的任务落为暂停；返回是否改写。
    pub(super) async fn park_ownerless_row(&mut self, task_id: &str) -> bool {
        if self.has_owner(task_id) {
            return false;
        }
        match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) if matches!(task.status, 0 | 1 | 5) => {}
            Ok(_) => return false,
            Err(error) => {
                crate::logger::report_error("download-manager", "load ownerless task", &error);
                return false;
            }
        }
        if let Err(error) = self.db.update_task_status(task_id, 2, "").await {
            crate::logger::report_error("download-manager", "persist task state", &error);
            return false;
        }
        self.emit_progress_from_db(task_id, 2, 0, "", 0).await;
        true
    }

    async fn delete_task_inner(
        &mut self,
        task_id: &str,
        delete_files: bool,
    ) -> Result<(), DeleteTaskError> {
        if self.bt_move_running(task_id) || self.edit_jobs.is_running(task_id) {
            return Err(DeleteTaskError::Cleanup(
                crate::error::DownloadError::Other(
                    "the task's data is being moved; delete it when the move has finished"
                        .to_owned(),
                ),
            ));
        }
        // 上次改目录留下的文件没收拾完：归属不明，不删成品；仅删记录照常放行。
        if delete_files
            && self
                .db
                .get_config(&crate::task_edit::storage::MovePlan::journal_key(task_id))
                .await
                .map_err(|error| DeleteTaskError::Record(error.into()))?
                .is_some()
        {
            return Err(DeleteTaskError::Cleanup(
                crate::error::DownloadError::Other(
                    "an earlier move left files that could not be cleaned up; remove only the task record to keep them"
                        .to_owned(),
                ),
            ));
        }
        // BT 搬移没做完时数据分在两处，不碰任何文件；目标盘可能再也接不回来，仅删记录要放行，
        // 否则任务既不能继续也删不掉。
        #[cfg(feature = "bt")]
        let split_by_move = self
            .db
            .get_config(&crate::bt_move::journal_key(task_id))
            .await
            .map_err(|error| DeleteTaskError::Record(error.into()))?
            .is_some();
        #[cfg(feature = "bt")]
        if split_by_move && delete_files {
            return Err(DeleteTaskError::Record(crate::error::DownloadError::Other(
                "the task's data move is unfinished; finish the move, or remove only the task record to keep the files"
                    .to_owned(),
            )));
        }

        let files_busy = || {
            DeleteTaskError::Cleanup(crate::error::DownloadError::Other(
                "File operations are busy; retry deletion after they finish".into(),
            ))
        };
        // Do not cancel or dequeue a task if file cleanup is already busy.
        // Release the probe before waiting for a downloader that may need the lock.
        if delete_files && self.db.try_lock_reuse_publication().is_none() {
            return Err(files_busy());
        }
        #[cfg(feature = "bt")]
        if delete_files {
            self.save_seeding_before_delete(&[task_id.to_owned()]).await;
        }
        // 限速器留到记录删除之后：删除失败时任务可能还在运行。
        self.retry.forget(task_id);
        // 没删成时留下的是暂停的任务：等待补写的失败不得再自动重试。
        self.stop_uncommitted(task_id);
        self.report_retry_pending();
        self.clear_pending_resolve(task_id);

        #[cfg(feature = "bt")]
        self.integrity_checks.cancel(task_id);
        self.file_hash_jobs.cancel(task_id);
        self.relocation_jobs.cancel(task_id);
        // Remove from pending queue if queued.
        if let Some(pos) = self.queue.pending.iter().position(|q| q.task_id == task_id) {
            self.queue.pending.remove(pos);
            // 移除排队任务后立即广播剩余排队任务位置(与 delete_tasks_batch 一致)。
            self.broadcast_queue_positions();
        }

        // Cancel the active download (if any) and wait for the spawned task
        // to exit, ensuring all network sockets and file handles are closed.
        // Mark this HLS worker for discard before normal cancellation can trigger finalization.
        let mut unfinished = false;
        // 删除可能失败并留下暂停的任务，重启不得把它拉起来。
        self.forget_startup_resume(task_id).await;
        let deadline = tokio::time::Instant::now() + DELETE_HANDLE_WAIT;
        if let Some(mut handle) = self.runs.discard(task_id) {
            let wait = wait_for_download_exit(&mut handle, deadline, "wait for deleted download");
            if self.receipts.collect_while(wait).await {
                self.runs.restore_worker(task_id, handle);
                unfinished = true;
            }
        }
        if !unfinished {
            match self.settle_stopped_workers(&[task_id], deadline).await {
                Ok(pending) => unfinished = !pending.is_empty(),
                Err(error) => {
                    crate::logger::report_error(
                        "download-manager",
                        "save finished download before deletion",
                        &error,
                    );
                    self.drain_queue().await;
                    return Err(DeleteTaskError::Record(error.into()));
                }
            }
        }
        if unfinished {
            // token 已取消、worker 尚未退出：转入暂停流程（落库 status 2 并登记为停止中），
            // 让迟到的 TaskDone 发布暂停态，任务不会停在「下载中」却没有 worker。
            self.park_undeleted_worker(task_id, true).await;
            return Err(DeleteTaskError::Cleanup(
                crate::error::DownloadError::Other(
                    "the download has not stopped; retry deletion after it stops".to_owned(),
                ),
            ));
        }
        let isolated_recording = if !delete_files {
            // Even a confirmed receipt can reference unretired inputs. A
            // record-only deletion must not attempt journal retirement.
            match self.db.recording_journal(task_id).await {
                Ok(journal) => journal.is_some(),
                Err(error) => {
                    self.park_undeleted_worker(task_id, false).await;
                    self.drain_queue().await;
                    return Err(DeleteTaskError::Record(error.into()));
                }
            }
        } else {
            if let Err(error) = crate::recording::journal::reconcile(&self.db, task_id).await {
                self.park_undeleted_worker(task_id, false).await;
                self.drain_queue().await;
                let message =
                    format!("{error}; remove only the task record to keep all recording files");
                self.warn_recording_kept(task_id, &message).await;
                return Err(DeleteTaskError::Cleanup(
                    crate::error::DownloadError::Other(message),
                ));
            }
            false
        };
        // 在 handle 等待之后加载 DB，确保获取到 spawned task 可能更新的最新 file_name。
        let mut cleanup_error: Option<crate::error::DownloadError> = None;
        let mut task = match self.db.load_cleanup_task(task_id).await {
            Ok(task) => task,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load task before deletion",
                    &error,
                );
                self.release_stopped_run(task_id);
                self.drain_queue().await;
                return Err(DeleteTaskError::Record(error.into()));
            }
        };
        // 归档中的任务在落位前不拥有成品，但随时可能落位：同样要锁到删完行。
        let publication = if delete_files
            && (self.archive_running(task_id)
                || task
                    .as_ref()
                    .is_some_and(|t| t.file_clear_state == FileClearState::None))
        {
            let Some(guard) = self.db.try_lock_reuse_publication() else {
                // Keep the active entry so the pause path can still reach its BT handle.
                if task.as_ref().is_some_and(|t| matches!(t.status, 0 | 1 | 5)) {
                    self.park_undeleted_worker(task_id, false).await;
                }
                self.drain_queue().await;
                self.sync_queue_occupancy();
                return Err(files_busy());
            };
            // 浏览器归档可能在上面读库之后才落位；拿到发布锁后位置与归属才确定。
            let archived = async {
                if self.claim_archived_output(task_id).await? {
                    self.db.load_cleanup_task(task_id).await
                } else {
                    Ok(None)
                }
            };
            match archived.await {
                Ok(Some(current)) => task = Some(current),
                Ok(None) => {}
                Err(error) => {
                    drop(guard);
                    self.drain_queue().await;
                    return Err(DeleteTaskError::Record(error.into()));
                }
            }
            if self.db.moving_outputs.has_live_paths() {
                let paths = match self
                    .plan_batch_deletion(&[task_id.to_owned()], BatchDeleteMode::Files)
                    .await
                {
                    Ok(plan) => match plan.files.get(task_id) {
                        Some(files) => Ok(files.overlaps_move(&self.db, task_id, true).await),
                        None => Ok(false),
                    },
                    Err(error) => Err(DeleteTaskError::Record(error.into())),
                };
                if !matches!(paths, Ok(false)) {
                    drop(guard);
                    if task.as_ref().is_some_and(|t| matches!(t.status, 0 | 1 | 5)) {
                        self.park_undeleted_worker(task_id, false).await;
                    }
                    self.drain_queue().await;
                    self.sync_queue_occupancy();
                    return Err(paths.err().unwrap_or_else(files_busy));
                }
            }
            Some(guard)
        } else {
            None
        };
        self.release_stopped_run(task_id);
        #[cfg(feature = "bt")]
        if split_by_move {
            task = None;
            if let Err(error) =
                remove_from_bt_session(task_id, self.bt_session.as_deref(), false).await
            {
                self.drain_queue().await;
                return Err(DeleteTaskError::Cleanup(error));
            }
        }
        if let Some(t) = task.filter(|_| !isolated_recording) {
            // 清理或重新绑定前保留的旧名字不能用于删除临时文件或释放预订。
            let cleanup_named_temps = t.file_clear_state == FileClearState::None;
            let delete_files = delete_files && cleanup_named_temps;
            // 最终产物认领判定（详见 task_owns_final_file）：未完成任务的
            // save_dir/file_name 可能是未 dedup 的原始名，指向早前同名任务
            // 留下的成品，删除文件时必须跳过。
            let exclude = [task_id.to_owned()];
            let is_bt = is_bt_url(&t.url);
            #[cfg(feature = "bt")]
            let cleanup_bt_stage =
                is_bt && cleanup_named_temps && (delete_files || !task_owns_final_file(t.status));
            #[cfg(feature = "bt")]
            let flat = if is_bt {
                match bt_downloader::FlatCompletionPaths::load(&self.db, task_id)
                    .await
                    .and_then(|flat| flat_deletion_journal(flat, cleanup_bt_stage))
                {
                    Ok(flat) => flat,
                    Err(error) => {
                        self.drain_queue().await;
                        return Err(DeleteTaskError::Cleanup(error.into()));
                    }
                }
            } else {
                None
            };
            #[cfg(feature = "bt")]
            let use_flat_deletion = flat.is_some();
            #[cfg(not(feature = "bt"))]
            let use_flat_deletion = false;
            let checksum_claim = self.checksum_preludes.get(task_id);
            let final_candidate =
                delete_files && !use_flat_deletion && task_owns_final_file(t.status);
            let partial_candidate =
                cleanup_named_temps && !is_bt && owns_main_partial(&t, checksum_claim);
            let can_remove_named_files = (final_candidate || partial_candidate)
                && !t.unowned_path
                && is_safe_file_name(&t.file_name)
                && !file_owned_by_others(&self.db, &t.save_dir, &t.file_name, &exclude).await;
            let owns_final = final_candidate
                && can_remove_named_files
                && !self.output_name_reserved(&t.save_dir, &t.file_name)
                && !crate::publication::is_linked_path(
                    &self.db,
                    &Path::new(&t.save_dir).join(&t.file_name),
                    &exclude,
                )
                .await;
            let owns_partial = partial_candidate
                && can_remove_named_files
                && self.partial_name_available_for_cleanup(&t, checksum_claim)
                && !file_owned_by_others(
                    &self.db,
                    &t.save_dir,
                    &format!("{}{}", t.file_name, crate::path_guard::TEMP_EXT),
                    &exclude,
                )
                .await;

            let holds_other_tasks = if is_bt && owns_final {
                match self.dirs_of_other_tasks(&HashSet::from([task_id])).await {
                    Ok(dirs) => dirs.contains(&Path::new(&t.save_dir).join(&t.file_name)),
                    Err(error) => {
                        drop(publication);
                        self.drain_queue().await;
                        return Err(DeleteTaskError::Record(error.into()));
                    }
                }
            } else {
                false
            };
            let mut files = DeleteFiles {
                owns_partial,
                recording_proofs: RecordingPartial::for_task(&t),
                checksum_claim: checksum_claim.cloned(),
                owns_final,
                holds_other_tasks,
                audio_paths: [None, None],
                is_bt,
                mux_temps: may_leave_mux_temps(&t),
                #[cfg(feature = "bt")]
                cleanup_bt_stage: cleanup_bt_stage && !use_flat_deletion,
                #[cfg(feature = "bt")]
                flat_deletion: Ok(None),
                mode: if delete_files {
                    BatchDeleteMode::Files
                } else {
                    BatchDeleteMode::KeepOutputs
                },
                artifacts: Vec::new(),
                save_dir: t.save_dir.clone(),
                file_name: t.file_name.clone(),
            };
            if let Err(error) = files.refuse_shared_directory().await {
                drop(publication);
                self.drain_queue().await;
                return Err(DeleteTaskError::Cleanup(error));
            }

            #[cfg(feature = "bt")]
            if is_bt
                && let Err(error) =
                    remove_from_bt_session(task_id, self.bt_session.as_deref(), false).await
            {
                crate::logger::report_error("download-manager", "delete BT task", &error);
                drop(publication);
                self.drain_queue().await;
                return Err(DeleteTaskError::Cleanup(error));
            }

            // Filter registered flat outputs before consuming the journal. Plugin-only
            // artifacts still use the existing name-based cleanup below.
            let artifact_names = if delete_files {
                Some(self.db.load_task_artifacts(task_id).await.map(|names| {
                    #[cfg(feature = "bt")]
                    let names = {
                        let mut names = names;
                        if let Some(paths) = &flat {
                            names.retain(|name| !paths.tracks_deletion_name(name));
                        }
                        names
                    };
                    names
                }))
            } else {
                None
            };

            #[cfg(feature = "bt")]
            if let Some(paths) = flat {
                use bt_downloader::FlatDeletionDisposition;

                let disposition = if delete_files {
                    let mut names = HashSet::new();
                    if !t.unowned_path {
                        for name in paths.tracked_deletion_names() {
                            if is_safe_file_name(name)
                                && !self.output_name_reserved(&t.save_dir, name)
                                && !file_owned_by_others(&self.db, &t.save_dir, name, &exclude)
                                    .await
                                && !crate::publication::is_linked_path(
                                    &self.db,
                                    &Path::new(&t.save_dir).join(name),
                                    &exclude,
                                )
                                .await
                            {
                                names.insert(name.to_owned());
                            }
                        }
                    }
                    FlatDeletionDisposition::Files(names)
                } else {
                    FlatDeletionDisposition::KeepOutputs
                };
                if let Err(error) = paths
                    .cleanup_for_deletion(&self.db, task_id, &t.save_dir, disposition)
                    .await
                {
                    self.drain_queue().await;
                    return Err(DeleteTaskError::Cleanup(error));
                }
            }

            if cleanup_named_temps {
                if !is_bt && !t.unowned_path {
                    files.audio_paths = self.audio_cleanup_paths(&t, &exclude, delete_files).await;
                }
                protect_reused_outputs(&self.db, &mut files, &exclude).await;
                if let Err(error) = remove_deleted_task_files(task_id, &files, None).await {
                    cleanup_error = Some(error);
                }
                if let Some(names) = artifact_names {
                    let result = match names {
                        Ok(names) => {
                            delete_task_artifact_files(&self.db, names, &files.save_dir, &exclude)
                                .await
                        }
                        Err(error) => Err(error.into()),
                    };
                    if let Err(error) = result {
                        crate::logger::report_error(
                            "download-manager",
                            "delete task artifacts",
                            &error,
                        );
                        cleanup_error.get_or_insert(error);
                    }
                }
            }
        }

        if let Some(error) = cleanup_error {
            drop(publication);
            crate::logger::report_error("download-manager", "delete task files", &error);
            self.drain_queue().await;
            self.sync_queue_occupancy();
            return Err(DeleteTaskError::Cleanup(error));
        }
        // 任务行删除后就查不到组归属：先登记组成员目录，删除成功后清理留空的组目录。
        let group_dirs = if delete_files {
            self.group_dir_targets(&[task_id.to_string()]).await
        } else {
            Vec::new()
        };
        let deleted = self.db.delete_task(task_id).await;
        // 删行之后才放锁：等锁的浏览器归档若先拿到，会把文件搬成无主成品。
        drop(publication);
        match deleted {
            Ok(sources) => self.broadcast_deleted_rss_sources(sources).await,
            Err(error) => {
                crate::logger::report_error("download-manager", "delete task record", &error);
                self.drain_queue().await;
                self.sync_queue_occupancy();
                return Err(DeleteTaskError::Record(error.into()));
            }
        }
        self.forget_deleted(task_id).await;
        self.prune_group_dirs(group_dirs, &[task_id.to_string()])
            .await;

        // Notify progress_reporter so it can remove its per-task HashMap
        // entries (states, last_dart_send, last_db_save).  Without this the
        // reporter leaks ~300-1400 bytes per deleted task indefinitely.
        if self
            .progress_tx
            .bound(FrameSource::Deleted)
            .send(ProgressUpdate {
                task_id: task_id.to_string(),
                downloaded_bytes: 0,
                total_bytes: 0,
                status: 4, // triggers cleanup at progress_reporter
                error_message: "deleted".to_string(),
                file_name: String::new(),
                segment_details: None,
                ..Default::default()
            })
            .await
            .is_err()
        {
            // 接收方随 actor/预览生命周期退出，不再需要此一次性通知。
            tracing::debug!("download-manager notification receiver closed");
        }

        // Bug 4 修复：被删除的任务从 auto_paused_ids 中移除，
        // 避免 clear_priority 之后徒劳地对已删除任务调用 resume_task，
        // 产生无意义的 DB 查询或错误日志。
        self.auto_paused_ids.retain(|id| id != task_id);

        // Boost 守卫：若优先任务被删除，取消 Boost 并恢复其他任务
        if self.priority_task_id.as_deref() == Some(task_id) {
            self.clear_priority().await;
        }

        // 组 GC 钩子：成员删除后清理无成员的孤儿组行（D8 生命周期）。
        let gc_count = self.db.gc_empty_groups().await.unwrap_or(0);
        if gc_count > 0 {
            self.send_all_groups().await;
        }
        // A slot freed up — try to start queued tasks.
        self.drain_queue().await;
        self.sync_queue_occupancy();
        self.maybe_wal_checkpoint().await;
        #[cfg(feature = "bt")]
        self.maybe_release_bt_session().await;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Batch operations — single IPC for N tasks
    // -----------------------------------------------------------------------

    /// 批量删除任务：取消在途下载、并发清理文件，再在一个事务里删掉清理成功的任务记录，
    /// 最后经 progress reporter 发一条 [`EngineEvent::TasksDeleted`]（排在这些任务已入队的
    /// 进度帧之后）。
    ///
    /// - 先取消任务并等写入方退出，再整批读取清理计划（不逐任务查询）；
    /// - 单个任务清理失败（文件删不掉、超时、清理任务 panic）只保留该任务，其余照常删除，
    ///   失败数见 [`BatchDeleteOutcome::failed`]；
    /// - 计划读取失败时不清理文件；提交失败时不删任何记录；两者都返回错误。
    /// - Shared outputs are only unlinked after successful commit and a check that no row still
    ///   claims them. A failure in this phase leaves the file, not the deleted records.
    pub async fn delete_tasks_batch(
        &mut self,
        task_ids: &[String],
        delete_files: bool,
    ) -> Result<BatchDeleteOutcome, crate::error::DbError> {
        self.delete_batch(
            task_ids,
            if delete_files {
                BatchDeleteMode::Files
            } else {
                BatchDeleteMode::KeepOutputs
            },
        )
        .await
    }

    /// Remove paused or failed task records and their partial data, not published files.
    pub async fn delete_unfinished_tasks(
        &mut self,
        task_ids: &[String],
    ) -> Result<BatchDeleteOutcome, crate::error::DbError> {
        let mut eligible = self.db.unfinished_cleanup_ids(task_ids).await?;
        eligible.retain(|id| !self.runs.is_active(id) && !self.runs.is_stopping(id));
        let mut outcome = self
            .delete_batch(&eligible, BatchDeleteMode::Unfinished)
            .await?;
        outcome.skipped += task_ids.len() - eligible.len();
        Ok(outcome)
    }

    async fn delete_batch(
        &mut self,
        task_ids: &[String],
        mode: BatchDeleteMode,
    ) -> Result<BatchDeleteOutcome, crate::error::DbError> {
        // Keep both active moves and recoverable split moves out of file cleanup.
        #[cfg(feature = "bt")]
        let pending_moves = if task_ids.is_empty() {
            Vec::new()
        } else {
            self.db
                .list_config_with_prefix(crate::bt_move::JOURNAL_PREFIX)
                .await?
        };
        #[cfg(feature = "bt")]
        let pending: HashSet<&str> = pending_moves
            .iter()
            .filter_map(|(key, _)| key.strip_prefix(crate::bt_move::JOURNAL_PREFIX))
            .collect();
        let unfinished_moves = self.db.unfinished_move_ids().await?;
        let can_delete = |id: &str| {
            // 上次改目录或搬移留下的文件没收拾完时只能删记录（同单删）。
            !(self.edit_jobs.is_running(id)
                || self.bt_move_running(id)
                || (unfinished_moves.contains(id) && mode != BatchDeleteMode::KeepOutputs))
        };
        let requested = task_ids.len();
        let kept: Vec<String>;
        let task_ids = if task_ids.iter().all(|id| can_delete(id)) {
            task_ids
        } else {
            kept = task_ids
                .iter()
                .filter(|id| can_delete(id))
                .cloned()
                .collect();
            kept.as_slice()
        };
        let moving = requested - task_ids.len();
        if task_ids.is_empty() {
            return Ok(BatchDeleteOutcome {
                failed: moving,
                ..BatchDeleteOutcome::default()
            });
        }
        #[cfg(feature = "bt")]
        if mode == BatchDeleteMode::Files {
            self.save_seeding_before_delete(task_ids).await;
        }
        if mode == BatchDeleteMode::Files && self.db.try_lock_reuse_publication().is_none() {
            return Ok(BatchDeleteOutcome {
                failed: moving + task_ids.len(),
                files_in_use: true,
                ..BatchDeleteOutcome::default()
            });
        }
        log_info!(
            "[manager] delete_batch: {} tasks, mode={:?}",
            task_ids.len(),
            mode
        );
        let deadline = tokio::time::Instant::now() + BATCH_DELETE_HANDLE_WAIT;
        let mut timed_out = self.stop_batch_downloads(task_ids, deadline).await;
        let stopped: Vec<&str> = task_ids
            .iter()
            .map(String::as_str)
            .filter(|id| !timed_out.contains(id))
            .collect();
        match self.settle_stopped_workers(&stopped, deadline).await {
            Ok(unfinished) => timed_out.extend(unfinished),
            Err(error) => {
                // 同批其余任务已经停下，不放掉登记就一直占着槽位。
                // 成品已发布、完成回执还在排队的除外：由回执收尾。
                for task_id in task_ids {
                    let finished = self.runs.generation(task_id).is_some_and(|generation| {
                        matches!(
                            self.receipts.finished_mut(task_id, generation),
                            Some(WorkerOutcome::Completed(_) | WorkerOutcome::Committed(_))
                        )
                    });
                    if self.runs.is_active(task_id) && !finished {
                        self.park_undeleted_worker(task_id, false).await;
                    }
                }
                self.finish_batch_deletion().await;
                return Err(error);
            }
        }
        // The stopped workers' seals isolate files of uncertain ownership.
        // Only explicit record-only deletion may drop these records, and it
        // must bypass the ordinary partial/artifact cleanup plan entirely.
        let seals = match self.db.list_config_with_prefix("recording_seal_").await {
            Ok(seals) => seals,
            Err(error) => {
                for task_id in task_ids {
                    if self.runs.is_active(task_id) {
                        self.park_undeleted_worker(task_id, false).await;
                    }
                }
                self.finish_batch_deletion().await;
                return Err(error);
            }
        };
        let mut isolated_recordings = HashSet::new();
        for (key, _) in seals {
            if let Some(id) = key.strip_prefix("recording_seal_")
                && let Some(requested) = task_ids.iter().find(|t| t.as_str() == id)
            {
                if mode == BatchDeleteMode::KeepOutputs {
                    isolated_recordings.insert(requested.clone());
                } else {
                    let message = "recording delivery is unresolved; remove only the task record to keep all recording files";
                    self.warn_recording_kept(id, message).await;
                    timed_out.insert(requested.as_str());
                }
            }
        }
        // 超时未停的任务保留记录：转入暂停流程，避免停在「下载中」却没有 worker（同单删）。
        // 并发槽由批量收尾统一 drain。
        for task_id in &timed_out {
            self.park_undeleted_worker(task_id, false).await;
        }
        let eligible;
        let task_ids = if timed_out.is_empty() {
            task_ids
        } else {
            eligible = task_ids
                .iter()
                .filter(|id| !timed_out.contains(id.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            eligible.as_slice()
        };
        let db = self.db.clone();
        let publication = if mode == BatchDeleteMode::Files && !task_ids.is_empty() {
            // Do not hold the lock while stopping downloaders: they may still need it.
            let Some(guard) = db.try_lock_reuse_publication() else {
                for task_id in task_ids {
                    if self.runs.is_active(task_id) {
                        self.park_undeleted_worker(task_id, false).await;
                    }
                }
                self.finish_batch_deletion().await;
                return Ok(BatchDeleteOutcome {
                    failed: moving + timed_out.len() + task_ids.len(),
                    files_in_use: true,
                    ..BatchDeleteOutcome::default()
                });
            };
            Some(guard)
        } else {
            None
        };
        let plan_ids = task_ids
            .iter()
            .filter(|id| !isolated_recordings.contains(*id))
            .cloned()
            .collect::<Vec<_>>();
        let plan = async {
            for task_id in &plan_ids {
                self.claim_archived_output(task_id).await?;
            }
            let BatchDeletePlan { files, owners } =
                self.plan_batch_deletion(&plan_ids, mode).await?;
            let claims = if mode == BatchDeleteMode::Files {
                Some(Arc::new(BatchDeleteClaims {
                    owners,
                    reused: self.db.reused_file_paths().await?,
                }))
            } else {
                None
            };
            Ok::<_, DbError>((files, claims))
        };
        let (mut plans, claims) = match plan.await {
            Ok(plan) => plan,
            Err(error) => {
                for task_id in task_ids {
                    if !self.runs.is_active(task_id) {
                        continue;
                    }
                    match self.db.load_task_by_id(task_id).await {
                        Ok(Some(task)) if matches!(task.status, 0 | 1 | 5) => {
                            Box::pin(self.pause_task_inner(task_id, false, false, false)).await;
                            self.release_limiter(task_id);
                        }
                        Ok(_) => {}
                        Err(error) => crate::logger::report_error(
                            "download-manager",
                            "load stopped task after batch delete planning failed",
                            &error,
                        ),
                    }
                }
                drop(publication);
                self.finish_batch_deletion().await;
                return Err(error);
            }
        };
        // 任务行删除后就查不到组归属：先登记组成员目录，删除成功后清理留空的组目录。
        let group_dirs = if mode == BatchDeleteMode::Files {
            self.group_dir_targets(task_ids).await
        } else {
            Vec::new()
        };

        let id_set: HashSet<&str> = task_ids.iter().map(String::as_str).collect();
        self.queue
            .pending
            .retain(|q| !id_set.contains(q.task_id.as_str()));
        self.broadcast_queue_positions();

        let mut publication = publication.map(Arc::new);
        let file_permits = Arc::new(Semaphore::new(DELETE_FILE_CONCURRENCY));
        let mut workers = Vec::with_capacity(task_ids.len());
        let mut failed = moving + timed_out.len();
        let mut skipped = 0;
        let mut files_in_use = false;
        let check_moves = publication.is_some() && db.moving_outputs.has_live_paths();
        let mut undeleted = Vec::new();
        // 种子目录里可能有同批任务的文件。并发删同一处，Windows 上会互相拒绝访问；
        // 里面的任务没删成时，整个目录也不能删。
        let nested_dirs: HashMap<String, PathBuf> =
            if plans.values().any(|files| files.is_bt && files.owns_final) {
                plans
                    .iter()
                    .map(|(id, files)| (id.clone(), PathBuf::from(&files.save_dir)))
                    .collect()
            } else {
                HashMap::new()
            };
        let mut containers = Vec::new();
        for task_id in task_ids {
            // A task may have completed while its worker wound down.
            if mode == BatchDeleteMode::Unfinished && !plans.contains_key(task_id) {
                skipped += 1;
                continue;
            }
            if check_moves
                && let Some(files) = plans.get(task_id)
                && files.overlaps_move(&db, task_id, true).await
            {
                if self.runs.is_active(task_id) {
                    self.park_undeleted_worker(task_id, false).await;
                }
                undeleted.push(task_id);
                files_in_use = true;
                failed += 1;
                continue;
            }
            self.release_stopped_run(task_id);
            let mut files = plans.remove(task_id.as_str());
            if isolated_recordings.contains(task_id) {
                // No file or artifact cleanup for an unresolved recording.
                files = None;
            }
            #[cfg(feature = "bt")]
            if pending.contains(task_id.as_str())
                && let Some(files) = &mut files
            {
                // 数据分在两处：只删记录，不碰任何文件（同单删）。
                files.mode = BatchDeleteMode::Records;
                files.flat_deletion = Ok(None);
            }
            let job = DeleteCleanup {
                claims: claims.clone(),
                task_id: task_id.clone(),
                files,
                publication: publication.clone(),
                #[cfg(feature = "bt")]
                db: self.db.clone(),
                #[cfg(feature = "bt")]
                bt_session: self.bt_session.clone(),
                file_permits: Arc::clone(&file_permits),
            };
            let container = job
                .files
                .as_ref()
                .filter(|files| {
                    files.is_bt && files.owns_final && files.mode != BatchDeleteMode::Records
                })
                .map(|files| Path::new(&files.save_dir).join(&files.file_name))
                .filter(|path| nested_dirs.values().any(|dir| dir.starts_with(path)));
            match container {
                Some(path) => containers.push((task_id, path, job)),
                None => workers.push((task_id, tokio::spawn(run_delete_cleanup(job)))),
            }
        }

        let mut results = Vec::with_capacity(workers.len() + containers.len());
        for (task_id, worker) in workers {
            results.push((task_id, worker.await));
        }
        // 由深到浅：里层的种子目录先删。
        containers.sort_by_key(|(_, path, _)| std::cmp::Reverse(path.components().count()));
        for (task_id, path, mut job) in containers {
            let kept_inside = undeleted
                .iter()
                .copied()
                .chain(
                    results
                        .iter()
                        .filter(|(_, result)| !matches!(result, Ok(Ok(_))))
                        .map(|(id, _)| *id),
                )
                .any(|id| {
                    nested_dirs
                        .get(id.as_str())
                        .is_some_and(|dir| dir.starts_with(&path))
                });
            if let Some(files) = &mut job.files {
                files.holds_other_tasks |= kept_inside;
            }
            results.push((task_id, tokio::spawn(run_delete_cleanup(job)).await));
        }

        let mut deferred = HashMap::new();
        let mut deleted = Vec::with_capacity(results.len());
        for (task_id, result) in results {
            match result {
                Ok(Ok(outputs)) => {
                    deleted.push(task_id.clone());
                    if let Some(outputs) = outputs {
                        for (name, file) in outputs.names {
                            match deferred.entry((outputs.save_dir.clone(), name)) {
                                std::collections::hash_map::Entry::Occupied(mut existing) => {
                                    DeferredDeleteFile::merge(existing.get_mut(), file);
                                }
                                std::collections::hash_map::Entry::Vacant(empty) => {
                                    empty.insert(file);
                                }
                            }
                        }
                    }
                }
                Ok(Err(error)) => {
                    crate::logger::report_error(
                        "download-manager",
                        "clean up task before batch deletion",
                        &error,
                    );
                    if matches!(error, crate::error::DownloadError::RecordingUnconfirmed(_)) {
                        self.warn_recording_kept(task_id, &error.to_string()).await;
                    }
                    files_in_use |= is_file_in_use_error(&error);
                    failed += 1;
                    undeleted.push(task_id);
                }
                Err(error) => {
                    undeleted.push(task_id);
                    if error.is_cancelled() {
                        tracing::debug!("task cleanup worker cancelled");
                    } else {
                        crate::logger::report_error(
                            "download-manager",
                            "join task cleanup worker",
                            &error,
                        );
                    }
                    failed += 1;
                }
            }
        }

        // 已移出队列与登记、记录保留：不能停在「等待」或「下载中」（同单删）。
        for task_id in undeleted {
            self.settle_undeleted_task(task_id).await;
        }

        // 有任务要删时持锁到删行之后（同单删）。
        if deleted.is_empty() {
            drop(publication.take());
        }

        if !deleted.is_empty() {
            let shared_outputs_failed;
            match self.db.delete_tasks_batch(&deleted).await {
                Ok(sources) => {
                    shared_outputs_failed = self
                        .unlink_shared_batch_outputs(deferred, &publication, &file_permits)
                        .await;
                    drop(publication);
                    for task_id in &deleted {
                        self.forget_deleted(task_id).await;
                    }
                    self.broadcast_deleted_rss_sources(sources).await;
                    self.prune_group_dirs(group_dirs, &deleted).await;
                }
                Err(error) => {
                    drop(publication);
                    crate::logger::report_error(
                        "download-manager",
                        "delete batch task records",
                        &error,
                    );
                    for task_id in &deleted {
                        self.settle_undeleted_task(task_id).await;
                    }
                    self.drain_queue().await;
                    self.sync_queue_occupancy();
                    return Err(error);
                }
            }
            let deleted_set: HashSet<&str> = deleted.iter().map(String::as_str).collect();
            self.auto_paused_ids
                .retain(|id| !deleted_set.contains(id.as_str()));
            if self
                .priority_task_id
                .as_deref()
                .is_some_and(|id| deleted_set.contains(id))
            {
                self.clear_priority().await;
            }
            let outcome = BatchDeleteOutcome {
                deleted: deleted.len(),
                shared_outputs_failed,
                failed,
                skipped,
                files_in_use,
            };
            // 经 reporter 发出：排在这些任务已入队的进度帧之后，并顺带清理其内部状态表。
            if self
                .progress_tx
                .send(ProgressUpdate {
                    deleted_tasks: deleted,
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("download-manager deletion receiver closed");
            }
            // 组 GC 钩子：批量删除后清理无成员的孤儿组行（D8 生命周期）。
            let gc_count = self.db.gc_empty_groups().await.unwrap_or(0);
            if gc_count > 0 {
                self.send_all_groups().await;
            }
            self.finish_batch_deletion().await;
            return Ok(outcome);
        }
        drop(publication);
        self.finish_batch_deletion().await;
        Ok(BatchDeleteOutcome {
            deleted: 0,
            failed,
            skipped,
            files_in_use,
            shared_outputs_failed: 0,
        })
    }

    /// 批量删除只回报保留了几个任务，单个删除在客户端只显示固定文案；原因写进该任务的动态。
    async fn warn_recording_kept(&self, task_id: &str, message: &str) {
        tracing::warn!(task_id, %message, "refused recording file deletion");
        if let Err(error) = crate::task_activity::record(
            &self.db,
            self.sink.as_ref(),
            task_id,
            "warning",
            message,
            None,
        )
        .await
        {
            tracing::warn!(task_id, %error, "could not persist recording deletion warning");
        }
    }

    async fn unlink_shared_batch_outputs(
        &self,
        deferred: HashMap<(String, String), DeferredDeleteFile>,
        publication: &Option<Arc<OwnedMutexGuard<()>>>,
        permits: &Arc<Semaphore>,
    ) -> usize {
        let db = &self.db;
        let mut cleanups: futures_util::stream::FuturesUnordered<_> = deferred
            .into_iter()
            .map(|((save_dir, name), file)| async move {
                // Re-read committed references, not the original selection. A failed
                // task may still claim this output (including via a path alias).
                let path = Path::new(&save_dir).join(&name);
                let claimed = tokio::time::timeout(DELETE_FILE_CLEANUP_TIMEOUT, async {
                    if !db.list_file_owners(&save_dir, &name).await?.is_empty() {
                        return Ok::<_, DbError>(true);
                    }
                    let base = cleanup_base_name(&name);
                    if file.partial
                        && base != name
                        && !db.list_file_owners(&save_dir, base).await?.is_empty()
                    {
                        return Ok(true);
                    }
                    let reused = db.reused_file_paths().await?;
                    Ok(crate::publication::linked_path_in(&reused, &path, &[]).await)
                })
                .await
                .map_err(|error| {
                    crate::error::DownloadError::Other(format!(
                        "checking surviving references to shared output {name}: {error}"
                    ))
                })??;
                if claimed {
                    return Ok(());
                }
                run_batch_file_cleanup(
                    &name,
                    publication.clone(),
                    Arc::clone(permits),
                    |deadline| async move {
                        if partial_owned_for_cleanup(file.checksum_claim.as_ref(), &path).await?
                            && file
                                .recording
                                .matches(&path, Some(recording_read_deadline(Some(deadline))))
                                .await?
                        {
                            unlink_batch_output(&path, file.allow_directory, deadline).await?;
                        }
                        Ok(())
                    },
                )
                .await
            })
            .collect();
        let mut failed = 0;
        while let Some(result) = cleanups.next().await {
            if let Err(error) = result {
                crate::logger::report_error(
                    "download-manager",
                    "remove shared output after batch deletion",
                    &error,
                );
                failed += 1;
            }
        }
        failed
    }

    /// worker 退出后、读任务行之前调用：等交给会话重建作业的 worker，提交排队中的完成结果，
    /// 再等完成后的清理放开路径。返回仍未停下的任务。
    ///
    /// # Errors
    /// 完成状态写不进库；登记与回执都保留，照常收尾。
    async fn settle_stopped_workers<'a>(
        &mut self,
        task_ids: &[&'a str],
        deadline: tokio::time::Instant,
    ) -> Result<HashSet<&'a str>, crate::error::DbError> {
        let mut unfinished = HashSet::new();
        self.receipts.drain();
        for &task_id in task_ids {
            if let Some(run) = self.runs.stopping(task_id)
                && run.handed_off
                && !self
                    .receipts
                    .wait_finished(task_id, run.generation, deadline)
                    .await
            {
                unfinished.insert(task_id);
                continue;
            }
            self.commit_queued_completion(task_id).await?;
        }
        for task_id in task_ids {
            if let Some(cleanup) = self.after_commits.get(*task_id)
                && tokio::time::timeout_at(deadline, cleanup.cancelled())
                    .await
                    .is_err()
            {
                tracing::warn!(task_id, "cleanup after completion is still running");
                // Recording cleanup can still own temporary input paths.
                // Do not retire a live journal underneath its reconciler.
                if self.db.recording_journal(task_id).await?.is_some() {
                    unfinished.insert(*task_id);
                }
            }
        }
        Ok(unfinished)
    }

    /// 删除等 worker 停止超时：记录保留并转入暂停。该 worker 是被取消的（不是用户暂停），
    /// 迟到的失败按「取消后暂停」收尾：无恢复请求时显示暂停，用户随后恢复则照常重试。
    ///
    /// 已经完成的不动：它的回执还在排队，照常收尾。
    pub(super) async fn park_undeleted_worker(&mut self, task_id: &str, drain_freed_slot: bool) {
        if self.committed_receipt_queued(task_id) {
            return;
        }
        Box::pin(self.pause_task_inner(task_id, false, drain_freed_slot, false)).await;
        if let Some(pending) = self.runs.stopping_mut(task_id) {
            pending.intent = StopIntent::Undeleted;
        }
    }

    /// 批量删除收尾：腾出的并发槽只在最后统一调度一次。
    async fn finish_batch_deletion(&mut self) {
        self.drain_queue().await;
        self.sync_queue_occupancy();
        self.maybe_wal_checkpoint().await;
        #[cfg(feature = "bt")]
        self.maybe_release_bt_session().await;
    }

    /// 其他任务的保存目录及其各级上级目录。
    async fn dirs_of_other_tasks(
        &self,
        exclude: &HashSet<&str>,
    ) -> Result<HashSet<PathBuf>, DbError> {
        let mut dirs = HashSet::new();
        for (id, save_dir) in self.db.task_save_dirs().await? {
            if exclude.contains(id.as_str()) {
                continue;
            }
            for dir in Path::new(&save_dir).ancestors() {
                if !dirs.insert(dir.to_owned()) {
                    break;
                }
            }
        }
        Ok(dirs)
    }

    /// 整批预读删除所需的库内事实，逐任务算出要清理的文件（库里已无记录的任务不在结果中）。
    pub(super) async fn plan_batch_deletion(
        &self,
        task_ids: &[String],
        mode: BatchDeleteMode,
    ) -> Result<BatchDeletePlan, crate::error::DbError> {
        let facts = self.db.load_deletion_facts(task_ids).await?;
        let batch: HashSet<&str> = task_ids.iter().map(String::as_str).collect();
        // For partial-only cleanup, even another selected task can protect a path.
        let claimed_by_other = |task: &crate::db::DeletionTask, file_name: &str| {
            !file_name.is_empty()
                && facts
                    .file_owners
                    .get(&task.save_dir)
                    .and_then(|names| names.get(file_name))
                    .is_some_and(|owners| {
                        owners.iter().any(|id| {
                            if mode == BatchDeleteMode::Files {
                                !batch.contains(id.as_str())
                            } else {
                                id != &task.task_id
                            }
                        })
                    })
        };
        let occupied_dirs = if mode == BatchDeleteMode::Files
            && facts
                .tasks
                .iter()
                .any(|task| task_owns_final_file(task.status) && is_bt_url(&task.url))
        {
            self.dirs_of_other_tasks(&batch).await?
        } else {
            HashSet::new()
        };
        let mut plans = HashMap::with_capacity(facts.tasks.len());
        for task in facts.tasks {
            if mode == BatchDeleteMode::Unfinished && !matches!(task.status, 2 | 4) {
                continue;
            }
            let unowned_path = task.unowned_path;
            let mode = if task.file_clear_state == FileClearState::None {
                mode
            } else {
                BatchDeleteMode::Records
            };
            let delete_partials = mode != BatchDeleteMode::Records;
            let delete_outputs = mode == BatchDeleteMode::Files;
            // 最终产物认领判定（详见 task_owns_final_file）：未完成任务的 file_name
            // 可能是未 dedup 的原始名，指向早前同名任务留下的成品。
            let is_bt = is_bt_url(&task.url);
            #[cfg(feature = "bt")]
            let cleanup_bt_stage =
                is_bt && delete_partials && (delete_outputs || !task_owns_final_file(task.status));
            #[cfg(feature = "bt")]
            let flat_deletion = if is_bt {
                use bt_downloader::FlatDeletionDisposition;

                bt_downloader::FlatCompletionPaths::decode(
                    &task.task_id,
                    facts.flat_journals.get(&task.task_id).map(String::as_str),
                )
                .and_then(|flat| flat_deletion_journal(flat, cleanup_bt_stage))
                .map(|flat| {
                    flat.map(|paths| {
                        let disposition = if delete_outputs {
                            let names = paths
                                .tracked_deletion_names()
                                .filter(|name| {
                                    !unowned_path
                                        && is_safe_file_name(name)
                                        && !claimed_by_other(&task, name)
                                        && !self.output_name_reserved(&task.save_dir, name)
                                })
                                .map(str::to_owned)
                                .collect();
                            FlatDeletionDisposition::Files(names)
                        } else {
                            FlatDeletionDisposition::KeepOutputs
                        };
                        (paths, disposition)
                    })
                })
            } else {
                Ok(None)
            };
            #[cfg(feature = "bt")]
            let use_flat_deletion = !matches!(&flat_deletion, Ok(None));
            #[cfg(not(feature = "bt"))]
            let use_flat_deletion = false;
            let checksum_claim = self.checksum_preludes.get(&task.task_id);
            let final_candidate =
                delete_outputs && !use_flat_deletion && task_owns_final_file(task.status);
            let partial_candidate =
                delete_partials && !is_bt && owns_main_partial(&task, checksum_claim);
            let can_remove_named_files = (final_candidate || partial_candidate)
                && !unowned_path
                && is_safe_file_name(&task.file_name)
                && !claimed_by_other(&task, &task.file_name);
            let artifacts = if delete_outputs {
                facts
                    .artifacts
                    .get(&task.task_id)
                    .into_iter()
                    .flatten()
                    .filter(|name| is_safe_file_name(name) && !claimed_by_other(&task, name))
                    .filter(|_name| {
                        #[cfg(feature = "bt")]
                        if let Ok(Some((paths, _))) = &flat_deletion {
                            return !paths.tracks_deletion_name(_name);
                        }
                        true
                    })
                    .map(|name| PathBuf::from(&task.save_dir).join(name))
                    .collect()
            } else {
                Vec::new()
            };
            let audio_paths = if delete_partials && !unowned_path {
                let output_name = if delete_outputs {
                    task.audio_output_name.as_str()
                } else {
                    ""
                };
                [task.audio_partial_name.as_str(), output_name].map(|name| {
                    let base = cleanup_base_name(name);
                    (is_safe_file_name(name)
                        && (delete_outputs || base != name)
                        && !claimed_by_other(&task, base)
                        && (base == name || !claimed_by_other(&task, name))
                        && !self.output_name_reserved(&task.save_dir, base))
                    .then(|| Path::new(&task.save_dir).join(name))
                })
            } else {
                [None, None]
            };
            let files = DeleteFiles {
                is_bt,
                recording_proofs: RecordingPartial::for_task(&task),
                mux_temps: may_leave_mux_temps(&task),
                #[cfg(feature = "bt")]
                cleanup_bt_stage,
                #[cfg(feature = "bt")]
                flat_deletion,
                mode,
                owns_final: final_candidate
                    && can_remove_named_files
                    && !self.output_name_reserved(&task.save_dir, &task.file_name),
                holds_other_tasks: is_bt
                    && occupied_dirs.contains(&Path::new(&task.save_dir).join(&task.file_name)),
                checksum_claim: checksum_claim.cloned(),
                owns_partial: partial_candidate
                    && can_remove_named_files
                    && self.partial_name_available_for_cleanup(&task, checksum_claim)
                    && !claimed_by_other(
                        &task,
                        &format!("{}{}", task.file_name, crate::path_guard::TEMP_EXT),
                    ),
                audio_paths,
                artifacts,
                save_dir: task.save_dir,
                file_name: task.file_name,
            };
            plans.insert(task.task_id, files);
        }
        Ok(BatchDeletePlan {
            files: plans,
            owners: facts.file_owners,
        })
    }

    /// Delete a named queue (tasks move to the builtin main queue) and
    /// broadcast.  Builtin queues (`main`/`later`) are protected.
    pub async fn delete_queue(&mut self, queue_id: String) {
        if is_builtin_queue(&queue_id) {
            log_info!(
                "[manager] delete_queue: builtin '{}' is protected",
                queue_id
            );
            return;
        }
        let moved_ids = match self.db.delete_queue(&queue_id).await {
            Ok(ids) => ids,
            Err(e) => {
                log_info!("[manager] delete_queue error: {}", e);
                return;
            }
        };
        // DB 已把任务迁到主队列；调度缓存和事件流必须在同一操作内跟进。
        self.db
            .speed_history_live()
            .contexts_changed(moved_ids.iter().map(String::as_str))
            .await;
        self.runs.reassign_queue(&queue_id, MAIN_QUEUE_ID);
        self.queue.pending.reassign_queue(&queue_id, MAIN_QUEUE_ID);
        self.retry.reassign_queue(&queue_id, MAIN_QUEUE_ID);
        for resuming in self.edit_resumes.values_mut().flatten() {
            if *resuming == queue_id {
                MAIN_QUEUE_ID.clone_into(resuming);
            }
        }
        // 清空通知要用到队列名，先发再删。
        self.sync_queue_occupancy();
        self.queue.settings.remove(&queue_id);
        self.limits.remove_queue(&queue_id);
        self.schedule_fired.retain(|(qid, _), _| qid != &queue_id);
        for task_id in moved_ids {
            self.sink.emit(EngineEvent::TaskQueueChanged {
                task_id,
                queue_id: MAIN_QUEUE_ID.to_owned(),
            });
        }
        // 位置事件更新待排任务的 queuePosition；全量任务快照是 queue_order
        // 已归零的权威来源，TaskQueueChanged 本身只包含归属 ID。
        // 队列迁移属于显式操作，位置必须在任务/队列快照之前同步收敛。
        self.queue.mark_reordered();
        self.drain_queue().await;
        self.flush_queue_positions();
        self.send_tasks_snapshot().await;
        log_info!("[manager] deleted queue: {}", queue_id);
        self.send_all_queues().await;
    }

    /// 删除整组：批量删除全部成员（结果语义同 [`Self::delete_tasks_batch`]）；组行由其尾部的
    /// GC 钩子（末个成员删除后 [`crate::db::Db::gc_empty_groups`]）自动回收。
    pub async fn delete_group(
        &mut self,
        group_id: &str,
        delete_files: bool,
    ) -> Result<BatchDeleteOutcome, crate::error::DbError> {
        let ids = self.db.group_member_ids(group_id).await?;
        self.delete_tasks_batch(&ids, delete_files).await
    }
}
