//! 文件选择：策略、索引与路径安全。

use super::session::SharedBtSession;
use super::short_id;
use crate::bt_types::BtHandle;
use crate::db::Db;
use crate::error::DownloadError;
use crate::events::EventSink;
use crate::logger::log_info;
use librqbit::Session;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// 句柄此刻选中的文件下标（优先级 > 0）；元数据未就绪（没有优先级表）返回 `None`。
pub(super) fn current_selection(handle: &BtHandle) -> Option<Vec<i32>> {
    let levels = handle.file_priorities();
    if levels.is_empty() {
        return None;
    }
    Some(
        levels
            .iter()
            .enumerate()
            .filter(|(_, level)| **level > 0)
            .filter_map(|(index, _)| i32::try_from(index).ok())
            .collect(),
    )
}

/// How a BT file selection reaches librqbit. A known subset is baked into
/// `AddTorrentOptions.only_files` at add time because `update_only_files` is
/// rejected while librqbit is Initializing; a dialog selection stays post-add (#90).
#[derive(Debug, PartialEq, Eq)]
pub enum BtSelectionStrategy {
    All,
    AtAdd(Vec<usize>),
    PostAdd,
}

/// Negative indices (the `-1` cancel sentinel or corrupt entries) are not valid
/// librqbit file ids and are dropped; an empty result means "not yet known".
pub fn decide_bt_selection_strategy(
    skip_file_selection: bool,
    pre_selected_indices: &[i32],
) -> BtSelectionStrategy {
    if skip_file_selection {
        return BtSelectionStrategy::All;
    }
    let subset: Vec<usize> = pre_selected_indices
        .iter()
        .copied()
        .filter(|&i| i >= 0)
        .map(|i| i as usize)
        .collect();
    if subset.is_empty() {
        // Empty input (dialog pending) or all-negative garbage (e.g. a corrupt
        // `[-2]`): never bake an empty `only_files`; defer to the post-add flow (#90).
        BtSelectionStrategy::PostAdd
    } else {
        debug_assert!(!subset.is_empty(), "AtAdd must never carry an empty subset");
        BtSelectionStrategy::AtAdd(subset)
    }
}

/// Wait out librqbit's `Initializing` window (which rejects `update_only_files`),
/// then apply the post-add selection. Returns `true` once applied (#90).
pub(super) async fn apply_only_files_after_init(
    session: &Arc<Session>,
    handle: &BtHandle,
    only: &HashSet<usize>,
    task_id: &str,
    cancelled: &AtomicBool,
    db: &Db,
    sink: &dyn EventSink,
) -> bool {
    const MAX_ATTEMPTS: u32 = 5;
    for attempt in 1..=MAX_ATTEMPTS {
        if cancelled.load(Ordering::SeqCst) {
            return false;
        }
        // librqbit's `wait_until_initialized` blocks for the whole hash-check;
        // race it against cancellation (polling the same AtomicBool the add loop
        // uses) so a pause/cancel is not stuck behind it (#90). BoxFuture is
        // Unpin, so `&mut` in select! needs no extra pinning.
        let mut init = handle.wait_until_initialized();
        let initialized = loop {
            tokio::select! {
                biased;
                r = &mut init => break r,
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if cancelled.load(Ordering::SeqCst) {
                        return false;
                    }
                }
            }
        };
        if cancelled.load(Ordering::SeqCst) {
            return false;
        }
        if let Err(e) = initialized {
            // A wait error is fatal: surface it via the caller's error path
            // instead of falling through and downloading unselected files (#90).
            log_info!(
                "[BT] task={} wait_until_initialized failed before applying file selection: {}",
                short_id(task_id),
                e
            );
            return false;
        }
        match session.update_only_files(handle, only).await {
            Ok(()) => {
                if cancelled.load(Ordering::SeqCst) {
                    return false;
                }
                return true;
            }
            Err(e) => {
                log_info!(
                    "[BT] task={} update_only_files attempt {}/{} failed: {} — waiting for init and retrying",
                    short_id(task_id),
                    attempt,
                    MAX_ATTEMPTS,
                    e
                );
                if attempt < MAX_ATTEMPTS
                    && let Err(journal_error) = crate::task_activity::record(
                        db,
                        sink,
                        task_id,
                        "retry",
                        format!("BT 文件选择第 {attempt}/{MAX_ATTEMPTS} 次应用失败，即将重试：{e}"),
                        None,
                    )
                    .await
                {
                    crate::log_error!("[task-activity] failed to persist retry: {}", journal_error);
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
    false
}

/// A failed selection save must not leave a handle eligible for Path R resume.
/// Preserve the DB error at the caller; teardown failures are secondary diagnostics.
pub(super) async fn discard_failed_bt_selection(shared_bt: &SharedBtSession, task_id: &str) {
    if let Err(error) = shared_bt.delete_task(task_id, false).await {
        crate::logger::report_error("BT", "discard handle after selection save failure", &error);
        // With delete_files=false, librqbit's only deletion error is an
        // already-absent session entry (for example a concurrent delete).
        // delete_task deliberately retains its cache on Err; this fatal setup
        // path must instead finish invalidation so Path R cannot reuse it.
        let handle = shared_bt.handles.lock().await.remove(task_id);
        if let Some(handle) = handle {
            shared_bt.unregister_torrent_id(handle.id()).await;
        }
        shared_bt.pause_epochs.lock().await.remove(task_id);
        shared_bt.pending_pauses.lock().await.remove(task_id);
        shared_bt.fastresume_tainted.lock().await.remove(task_id);
        shared_bt.verified_staging.lock().await.remove(task_id);
        crate::bt_partfile::remove_sidecar(&shared_bt.parts_sidecar_path(task_id));
    }
}

/// 落库新目录与选择。选择写入失败时把目录改回，避免半迁状态。
pub(super) async fn persist_relocated_selection(
    db: &Db,
    task_id: &str,
    current_dir: &str,
    new_dir: &str,
    file_name: &str,
    indices: &[i32],
    file_count: usize,
) -> Result<Vec<i32>, DownloadError> {
    let valid: Vec<i32> = indices
        .iter()
        .copied()
        .filter(|&index| index >= 0)
        .collect();
    let is_all = valid.is_empty() || (file_count > 0 && valid.len() >= file_count);
    let indices_to_save: &[i32] = if is_all { &[] } else { &valid };
    db.set_task_location(task_id, new_dir, file_name).await?;
    if let Err(error) = db
        .save_bt_selected_files(task_id, indices_to_save, is_all)
        .await
    {
        if let Err(revert) = db.set_task_location(task_id, current_dir, file_name).await {
            crate::logger::report_error(
                "BT",
                "revert save directory after selection save failure",
                &revert,
            );
        }
        return Err(error.into());
    }
    log_info!(
        "[BT] task={} persisted relocated selection ({}/{} files, is_all={}) at {}",
        short_id(task_id),
        valid.len(),
        file_count,
        is_all,
        new_dir
    );
    Ok(if is_all { Vec::new() } else { valid })
}

impl BtSelectionStrategy {
    pub fn only_files_for_add(&self) -> Option<Vec<usize>> {
        match self {
            BtSelectionStrategy::AtAdd(subset) => Some(subset.clone()),
            BtSelectionStrategy::All | BtSelectionStrategy::PostAdd => None,
        }
    }
}
