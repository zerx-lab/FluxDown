//! 单个 BT 任务的下载主循环。

use super::BtDisplayProgress;
use super::BtDownloadParams;
use super::BtInnerExit;
use super::BtInnerParams;
use super::PROGRESS_LOG_INTERVAL;
use super::STATUS_COMPLETED;
use super::STATUS_DOWNLOADING;
use super::STATUS_ERROR;
use super::STATUS_PREPARING;
use super::StagedFileStamp;
use super::bt_runtime;
use super::bt_stage_dir;
use super::build_add_torrent_options;
use super::build_bt_segments;
use super::cleanup_empty_stage;
use super::cleanup_preflight_dirs;
use super::completion::CompletionLayout;
use super::completion::CompletionLayoutInput;
use super::completion::CompletionMoveOutcome;
use super::completion::PlannedCompletion;
use super::completion::accepted_custom_name;
use super::completion::capture_staging_snapshot;
use super::completion::clean_completed_staging;
use super::completion::completion_plan;
use super::completion::format_completion_move_error;
use super::completion::move_completion_item;
use super::completion::plan_completion_outputs;
use super::completion::preflight_completion_destinations;
use super::completion::record_completion_kind;
use super::completion::restore_unfinished_completion;
use super::current_relative_path;
use super::flat_paths::FlatCompletionPaths;
use super::flat_paths::publish_flat_completion_item;
use super::flat_paths::recover_flat_completion;
use super::magnet::MAGNET_METADATA_TIMEOUT;
use super::magnet::source_with_resolved_metadata;
use super::relocate_bt_save_dir;
use super::relocate_restart;
use super::rule_discovery::Discovery;
use super::save_dirs_differ;
use super::selection::BtSelectionStrategy;
use super::selection::apply_only_files_after_init;
use super::selection::current_selection;
use super::selection::decide_bt_selection_strategy;
use super::selection::discard_failed_bt_selection;
use super::session::readd_if_output_folder_mismatch;
use super::set_hidden;
use super::short_id;
use super::stage_dir_has_real_data;
use super::torrent_wire_path;
use super::verify::verify_staged_pieces;
use crate::bt_seeding::SeedingRegistration;
use crate::downloader::outcome::{AfterCommit, Completion};
use crate::error::DownloadError;
use crate::job::ProgressUpdate;
use crate::logger::log_error;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::model::BtFileEntry;
use crate::selection::SelectionOutcome;
use librqbit::AddTorrentResponse;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

/// 同一种子正由另一个任务使用，而本任务已有下载数据：报错保留，不按重复占位删除。
fn torrent_in_use() -> DownloadError {
    DownloadError::Other(
        "another task is already using this torrent; stop or remove that task, then resume this one"
            .to_owned(),
    )
}

// ---------------------------------------------------------------------------
// Main entry point
// ---------------------------------------------------------------------------

/// Run a BT download for a magnet link using the shared session.
///
/// This function is designed to be `tokio::spawn`-ed from the download manager
/// just like `downloader::run_download` or `ftp_downloader::run_ftp_download`.
///
/// The actual BT work (add_torrent, progress polling) runs on the shared BT
/// runtime; this function bridges between the main `current_thread` runtime
/// and the BT runtime.
///
/// `discovery` 携带规则阶段已取得的元数据；`selection_ready` 在选片已定、可以热改选择时置位。
pub(crate) async fn run_with_discovery(
    params: BtDownloadParams,
    mut discovery: Discovery,
    selection_ready: Option<Arc<AtomicBool>>,
) -> Result<Completion, DownloadError> {
    let task_id = params.task_id.clone();

    // 1. Switch to "preparing" status
    crate::downloader::enter_run_phase(&params.db, &task_id, STATUS_PREPARING).await?;
    if params
        .progress_tx
        .send(ProgressUpdate {
            task_id: task_id.clone(),
            downloaded_bytes: 0,
            total_bytes: 0,
            status: STATUS_PREPARING,
            error_message: String::new(),
            file_name: String::new(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("BT progress receiver closed during shutdown");
        return Err(DownloadError::Cancelled);
    }

    log_info!(
        "[BT] task={} starting bt download (shared session)...",
        short_id(&task_id)
    );

    // 2. Run the actual BT download on the shared multi-thread runtime.
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_clone = cancelled.clone();
    let cancel_token = params.cancel_token.clone();

    // Forward cancellation from CancellationToken to AtomicBool
    let cancelled_for_watcher = cancelled.clone();
    let cancel_watcher = tokio::spawn(async move {
        cancel_token.cancelled().await;
        cancelled_for_watcher.store(true, Ordering::SeqCst);
    });

    let mut save_dir = params.save_dir;
    let mut existing_handle = params.existing_handle;
    let mut pre_selected_indices = params.pre_selected_indices;
    let mut skip_file_selection = params.skip_file_selection;
    let mut torrent_source = Some(params.torrent_source);
    let mut relocated = false;
    let db = params.db;
    let progress_tx = params.progress_tx;
    let sink = params.sink;
    let session = params.session;
    let bt_runtime = params.bt_runtime;
    let shared_bt = params.shared_bt;
    let mut custom_name = params.custom_name;
    let selector = params.selector;
    let upload_limit_bps = params.upload_limit_bps;

    // Spawn the BT download on the shared multi-thread BT runtime.
    // The returned JoinHandle can be safely .await-ed from any runtime
    // (including our current_thread main runtime) — it uses waker-based
    // notification, not runtime-specific polling.  This avoids occupying
    // a thread from tokio's blocking thread pool for the entire download
    // duration, which previously caused thread-pool starvation under
    // many concurrent BT tasks.
    //
    // 选择窗改了保存目录时内层返回 Relocate（旧 staging 已清、库已改）。这里最多
    // 重跑一次：新目录、无旧句柄、选择已知，走 Path A/S，不再弹窗。出错时清理的是
    // 当时的 save_dir。
    loop {
        let Some(source) = torrent_source.take() else {
            cancel_watcher.abort();
            return Err(DownloadError::Other(
                "BT restart missing torrent source".into(),
            ));
        };
        let save_dir_now = save_dir.clone();
        let inner_params = BtInnerParams {
            selection_ready: selection_ready.clone(),
            discovery: std::mem::take(&mut discovery),
            task_id: task_id.clone(),
            torrent_source: source,
            save_dir: save_dir_now.clone(),
            db: db.clone(),
            progress_tx: progress_tx.clone(),
            sink: sink.clone(),
            cancelled: cancelled_clone.clone(),
            cancel_token: params.cancel_token.clone(),
            session: session.clone(),
            shared_bt: shared_bt.clone(),
            existing_handle: existing_handle.take(),
            pre_selected_indices: pre_selected_indices.clone(),
            skip_file_selection,
            custom_name: custom_name.clone(),
            selector: selector.clone(),
            upload_limit_bps,
        };
        let result = bt_runtime
            .spawn(async move { bt_download_inner(inner_params).await })
            .await;
        match result {
            Ok(Ok(BtInnerExit::Finished(done))) => {
                cancel_watcher.abort();
                return Ok(done);
            }
            Ok(Ok(BtInnerExit::Relocate {
                save_dir: new_dir,
                indices,
                torrent_source: source,
            })) => {
                if relocated {
                    cancel_watcher.abort();
                    cleanup_empty_stage(&save_dir_now, &task_id).await;
                    return Err(DownloadError::Other(
                        "BT save directory relocation ran twice".into(),
                    ));
                }
                relocated = true;
                torrent_source = Some(source);
                // 选择窗可能同时改了名字（已落库）；重跑沿用它。
                let chosen_name = db.load_bt_custom_name(&task_id).await?;
                if !chosen_name.is_empty() {
                    custom_name = chosen_name;
                }
                // 下一趟的失败清理用 restart.save_dir（新目录），不再碰旧 staging。
                let restart = relocate_restart(new_dir, indices);
                save_dir = restart.save_dir;
                existing_handle = None;
                skip_file_selection = restart.skip_file_selection;
                pre_selected_indices = restart.pre_selected_indices;
                continue;
            }
            Ok(Err(error)) => {
                cancel_watcher.abort();
                cleanup_empty_stage(&save_dir_now, &task_id).await;
                return Err(error);
            }
            // JoinError has two causes:
            //   1. The spawned task panicked → treat as error (existing behaviour).
            //   2. The BT runtime was shut down (e.g. maybe_release_bt_session called
            //      while this task was still winding down after pause_task cancelled it).
            //      In that case cancelled is already true, so treat it as Cancelled to
            //      prevent the task from being marked as failed/error in the DB.
            Err(join_err) => {
                cancel_watcher.abort();
                cleanup_empty_stage(&save_dir_now, &task_id).await;
                if join_err.is_cancelled() && cancelled.load(Ordering::SeqCst) {
                    log_info!(
                        "[BT] task={} JoinError while cancelled (runtime shutdown during pause) — treating as Cancelled",
                        short_id(&task_id)
                    );
                    return Err(DownloadError::Cancelled);
                }
                return Err(DownloadError::Other(format!(
                    "BT task panicked: {join_err}"
                )));
            }
        }
    }
}

pub(super) async fn bt_download_inner(p: BtInnerParams) -> Result<BtInnerExit, DownloadError> {
    let BtInnerParams {
        selection_ready,
        discovery,
        task_id,
        torrent_source,
        save_dir,
        db,
        progress_tx,
        sink,
        cancelled,
        cancel_token,
        session,
        shared_bt,
        existing_handle,
        pre_selected_indices,
        skip_file_selection,
        mut custom_name,
        selector,
        upload_limit_bps,
    } = p;

    // Record whether this is a resume of an existing handle *before*
    // existing_handle is moved into Phase 2.  When true we skip Phase 3.5
    // entirely because librqbit already retains the previous update_only_files
    // state internally.
    let had_existing_handle = existing_handle.is_some();
    let selection_strategy =
        decide_bt_selection_strategy(skip_file_selection, &pre_selected_indices);

    // Restore any private staged file and discard partial copies before rqbit
    // can recreate missing staging paths or consume space in the save folder.
    recover_flat_completion(&db, &task_id, &save_dir).await?;

    // -----------------------------------------------------------------------
    // Phase 1: Send initial file name from dn= parameter so user sees something
    // -----------------------------------------------------------------------

    let dn_name = torrent_source.display_name().unwrap_or_default();
    if !dn_name.is_empty() {
        db.update_task_file_info(&task_id, &dn_name, 0).await?;
        if progress_tx
            .send(ProgressUpdate {
                task_id: task_id.clone(),
                downloaded_bytes: 0,
                total_bytes: 0,
                status: STATUS_PREPARING,
                error_message: String::new(),
                file_name: dn_name.clone(),
                segment_details: None,
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("BT progress receiver closed during shutdown");
            return Err(DownloadError::Cancelled);
        }
    }

    // -----------------------------------------------------------------------
    // Phase 2: Obtain torrent handle
    //
    // If we have an existing handle (resumed from pause), just unpause it.
    // Otherwise add a new torrent to the session.
    // -----------------------------------------------------------------------

    let handle = if let Some(h) = existing_handle {
        log_info!(
            "[BT] task={} reusing existing handle (resume)",
            short_id(&task_id)
        );
        // Handle was already unpaused by SharedBtSession::resume_task,
        // so we can go straight to the progress loop.
        h
    } else {
        // Use a task-scoped staging directory so that concurrent BT tasks
        // with identical torrent names never collide on disk.
        // Because output_folder is set explicitly (sub_folder = None), librqbit
        // writes each file flat at  save_dir/.bt_stage_<task_id>/<relative_path>
        // — it does NOT prepend the torrent-name folder (that default applies
        // only when output_folder is None; see librqbit session.rs). The
        // torrent-name container is recreated by compute_completion_layout when
        // moving the result to its final deduplicated path after download.
        let stage_dir = bt_stage_dir(&save_dir, &task_id);
        // Create the staging directory now (before librqbit does) so we can
        // immediately mark it hidden.  librqbit uses `overwrite: true` and
        // will reuse the directory if it already exists.
        if let Err(e) = crate::path_guard::ensure_dir_sync(&stage_dir) {
            log_info!(
                "[BT] task={} failed to pre-create staging dir '{}': {}",
                short_id(&task_id),
                stage_dir.display(),
                e
            );
            return Err(e.into());
        } else {
            set_hidden(&stage_dir);
        }
        if let Some(hash) = torrent_source.info_hash_hex() {
            // 重复种子前置判定：同 info-hash 已被会话内**其他**任务持有
            // （下载或做种）时，无需等 add_torrent 解析元数据后返回
            // AlreadyManaged，此处直接拒绝——磁力链接自带 info-hash，判定
            // 零等待。占位任务行不以「失败」示人：只落重复标记，manager
            // 在 on_task_done 识别后删除本行并发 DuplicateTorrentDetected
            // 事件（宿主弹提示指向已有任务）。owner == 本任务时不算重复
            //（会话残留自身条目的恢复场景），照常走 add 拿回句柄。
            let dup_torrent_id = shared_bt.session.with_torrents(|iter| {
                for (tid, t) in iter {
                    if t.info_hash().as_string() == hash {
                        return Some(tid);
                    }
                }
                None
            });
            if let Some(tid) = dup_torrent_id {
                let owner = shared_bt.task_for_torrent(tid).await;
                if owner.as_deref() != Some(task_id.as_str()) {
                    let owner = owner.unwrap_or_else(|| "unknown".to_string());
                    log_info!(
                        "[BT] task={} torrent already managed by task={} (id={}), rejecting duplicate before add",
                        short_id(&task_id),
                        short_id(&owner),
                        tid
                    );
                    // 恢复的任务已有下载数据，不是重复添加的占位行：保留它和数据。
                    if stage_dir_has_real_data(&stage_dir) {
                        return Err(torrent_in_use());
                    }
                    // 预建的 staging 目录是空壳，直接清掉。
                    if let Err(error) = std::fs::remove_dir_all(&stage_dir)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        log_warn!(
                            "[BT] staging residue cleanup failed for {}: {}",
                            &stage_dir.display(),
                            error
                        );
                    }
                    return Err(DownloadError::DuplicateTorrent { owner_id: owner });
                }
            }
            let sidecar = shared_bt.parts_sidecar_path(&task_id);
            let dirs = (Path::new(&save_dir), stage_dir.as_path());
            match restore_unfinished_completion(&db, &task_id, dirs, sidecar, &hash, None).await {
                Ok(0) => {}
                Ok(count) => log_info!(
                    "[BT] task={} took back {count} file(s) from an unfinished completion",
                    short_id(&task_id)
                ),
                // 搬不回来就照旧重下缺的部分。
                Err(error) => log_warn!(
                    "[BT] task={} could not take back landed files: {error:#}",
                    short_id(&task_id)
                ),
            }
            // BUG-BT-PHANTOM-PIECES guard: if the staging dir holds no real
            // data (fresh task, or partial data lost while paused — e.g. the
            // dir was deleted externally), a leftover `{hash}.bitv` from an
            // earlier run still claims completed pieces.  librqbit would
            // accept it (its sampling validation ignores hash mismatches —
            // see `clear_stale_fastresume`) and never re-download those
            // pieces, producing a "finished" file with zero-filled holes.
            // Delete the bitfield up front so the re-add does a genuine
            // initial check.  同 hash 活在会话里的情形已在上方拒绝/放行，
            // 走到这里 `.bitv` 若存在必是陈旧残留。
            if !stage_dir_has_real_data(&stage_dir) {
                shared_bt.clear_stale_fastresume(&hash);
            }
            // 走到这里 `.bitv` 仍存在 ⇒ 本次 add 的 have-bits 可能经采样式
            // fastresume 校验恢复（对哈希不匹配宽容）——完成期保留全量
            // 重哈希。反之（无位图）librqbit 只能全量初检 + Live 逐片
            // 写盘读回校验，have-bits 全部有磁盘依据。
            if shared_bt.bitv_path(&hash).exists() {
                shared_bt.mark_fastresume_tainted(&task_id).await;
            }
        } else {
            // info-hash 未知（异常 magnet / 损坏种子字节）：无从判断是否
            // 存在既有位图，保守按「可能恢复」处理。
            shared_bt.mark_fastresume_tainted(&task_id).await;
        }
        let stage_dir_str = stage_dir.to_string_lossy().into_owned();
        // A known subset must be baked into add options here; a post-add update
        // is rejected while librqbit is Initializing (#90).
        if let Some(subset) = selection_strategy.only_files_for_add() {
            log_info!(
                "[BT] task={} baking {} pre-selected file(s) into add options (only_files) to survive librqbit init",
                short_id(&task_id),
                subset.len()
            );
        }
        let mut add_opts =
            build_add_torrent_options(&selection_strategy, stage_dir_str.clone(), upload_limit_bps);
        shared_bt.apply_task_options(&task_id, &mut add_opts).await;
        discovery.apply(&mut add_opts);
        let add_input = shared_bt.add_input(&torrent_source, &mut add_opts);

        log_info!(
            "[BT] task={} adding torrent to shared session (metadata resolution may take a while)...",
            short_id(&task_id)
        );

        let session_for_add = session.clone();
        let shared_bt_for_add = shared_bt.clone();
        let task_id_for_add = task_id.clone();
        // Create the RAII guard before spawning so `maybe_release_bt_session`
        // sees the in-flight task even if `bt_download_inner` is cancelled
        // immediately after.  The guard decrements on drop — panic-safe.
        let inflight = shared_bt.inflight_guard();
        let add_abort = Arc::new(tokio::sync::Notify::new());
        let add_abort_for_task = add_abort.clone();
        // 清掉上一轮（超时/取消）遗留的 pending 意图，避免毒化本次 add。
        shared_bt.clear_pending_intents(&task_id).await;
        let add_handle = tokio::spawn(async move {
            // Move the guard into the task so it is dropped (and thus
            // decrements) when the task finishes normally *or* panics.
            let _inflight = inflight;
            let result = tokio::select! {
                r = session_for_add.add_torrent(add_input, Some(add_opts)) => r,
                _ = add_abort_for_task.notified() => {
                    return Err(anyhow::anyhow!("BT add aborted before metadata resolved"));
                }
            };
            // If delete_task was called while we were waiting for metadata
            // (handle not yet in `handles`, run_with_discovery already returned
            // Err(Cancelled)), apply the pending delete now that we have the
            // torrent ID.  This prevents orphaned files from magnets whose
            // DHT metadata resolved after the user deleted the task.
            //
            // TOCTOU note: `bt_download_inner`'s main loop stores the handle in
            // `handles` only on the success path; on a cancel it returns early
            // *before* `store_handle`.  Meanwhile `delete_task` (download_manager)
            // removes-from-`handles` (a miss, since not yet stored) and then
            // `register_pending_delete`.  If this detached task only checked
            // `take_pending_delete` once and that check raced *ahead* of the
            // `register_pending_delete`, the pending entry would never be
            // consumed and the torrent would leak in the librqbit session.
            //
            // To close the window we register the handle here and re-check the
            // pending-delete map afterwards (double-checked consumption):
            //   1. take_pending_delete → if set, delete now (no need to store).
            //   2. else store_handle, then take_pending_delete *again*; if a
            //      delete arrived in between, delete now and drop the handle.
            // Because `delete_task` writes the pending entry *after* its
            // handles-miss, at least one of the two checks (or `delete_task`'s
            // own handle lookup, once stored) always observes the delete.
            if let Ok(ref resp) = result {
                match resp {
                    AddTorrentResponse::Added(id, handle) => {
                        let id = *id;
                        let handle = handle.clone();
                        if let Some(del_files) = shared_bt_for_add
                            .take_pending_delete(&task_id_for_add)
                            .await
                        {
                            // Delete was requested before we got here.
                            shared_bt_for_add
                                .register_torrent_id(id, &task_id_for_add)
                                .await;
                            shared_bt_for_add
                                .store_handle(&task_id_for_add, handle)
                                .await;
                            if let Err(error) = shared_bt_for_add
                                .delete_task(&task_id_for_add, del_files)
                                .await
                            {
                                log_error!("[BT] pending delete failed after add: {}", error);
                                return Err(anyhow::Error::new(error));
                            }
                            log_info!(
                                "[BT] task={} pending delete applied after add_torrent (delete_files={})",
                                short_id(&task_id_for_add),
                                del_files
                            );
                        } else {
                            // No delete yet — publish the handle so pause/resume/
                            // delete can find it, then re-check for a delete that
                            // may have raced in just after our first check.  We
                            // also register the torrent_id so `delete_task` can
                            // clean up the mapping.
                            shared_bt_for_add
                                .register_torrent_id(id, &task_id_for_add)
                                .await;
                            shared_bt_for_add
                                .store_handle(&task_id_for_add, handle)
                                .await;
                            if let Some(del_files) = shared_bt_for_add
                                .take_pending_delete(&task_id_for_add)
                                .await
                            {
                                // A delete arrived between the two checks; consume
                                // it and remove the handle we just stored
                                // (delete_task also unregisters the torrent_id).
                                if let Err(error) = shared_bt_for_add
                                    .delete_task(&task_id_for_add, del_files)
                                    .await
                                {
                                    log_error!(
                                        "[BT] pending delete failed after handle publication: {}",
                                        error
                                    );
                                    return Err(anyhow::Error::new(error));
                                }
                                log_info!(
                                    "[BT] task={} pending delete applied on re-check after store_handle (delete_files={})",
                                    short_id(&task_id_for_add),
                                    del_files
                                );
                            } else {
                                // 元数据窗口内的暂停意图：add 完成后补执行，保留已暂停句柄。
                                shared_bt_for_add
                                    .apply_pending_pause(&task_id_for_add)
                                    .await;
                            }
                        }
                    }
                    AddTorrentResponse::AlreadyManaged(id, _handle) => {
                        // The torrent is owned by another task.  We must NOT
                        // store its handle under our task_id, nor unconditionally
                        // delete it (that would clobber the real owner).  Only
                        // consume a pending delete if this very task owns the
                        // torrent_id mapping — otherwise leave it to the owner.
                        if let Some(del_files) = shared_bt_for_add
                            .take_pending_delete(&task_id_for_add)
                            .await
                        {
                            let owner = shared_bt_for_add.task_for_torrent(*id).await;
                            if owner.as_deref() == Some(task_id_for_add.as_str()) {
                                if let Err(error) = shared_bt_for_add
                                    .delete_task(&task_id_for_add, del_files)
                                    .await
                                {
                                    log_error!(
                                        "[BT] pending delete of owned torrent failed: {}",
                                        error
                                    );
                                    return Err(anyhow::Error::new(error));
                                }
                                log_info!(
                                    "[BT] task={} pending delete applied (already-managed, owned by us, delete_files={})",
                                    short_id(&task_id_for_add),
                                    del_files
                                );
                            } else {
                                log_info!(
                                    "[BT] task={} pending delete skipped — torrent owned by another task",
                                    short_id(&task_id_for_add)
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            result
            // `_inflight` drops here → decrement_inflight_add() called
        });

        // Send "preparing" heartbeats while waiting for metadata.
        let mut add_handle = add_handle;
        let is_magnet_source = torrent_source.is_magnet();
        let add_started = Instant::now();
        let h = loop {
            if cancelled.load(Ordering::SeqCst) {
                if is_magnet_source {
                    // 磁力仍在元数据阶段：会话里没有该种子，直接中止 add。
                    // 已返回的 add 由其闭包内的 pending delete / pending pause 处理。
                    add_abort.notify_one();
                } else {
                    // .torrent 的 add 近乎瞬时且不可中止：登记暂停意图，让闭包
                    // 在 add 完成后按暂停处理，避免幽灵下载。
                    shared_bt.pause_task(&task_id).await?;
                }
                drop(add_handle);
                return Err(DownloadError::Cancelled);
            }

            // Magnet metadata resolution timeout (#379).  Detach the add task
            // (same rationale as the cancel path above) and register a
            // pending delete so the torrent is removed from the session if
            // metadata ever resolves later.  The error message deliberately
            // avoids `is_retriable_error` keywords ("timeout"/"timed out") —
            // auto-retrying a dead magnet would just burn another 5 minutes
            // and pop the file-selection dialog at an unexpected moment.
            if is_magnet_source && add_started.elapsed() >= MAGNET_METADATA_TIMEOUT {
                // 元数据阶段 add_torrent 尚未把种子放进会话，直接中止即可，
                // 不留永不结束的后台 add（会让 inflight_adds 钉住会话释放）。
                add_abort.notify_one();
                drop(add_handle);
                let msg = format!(
                    "magnet metadata resolution took too long ({}s) — no peers/DHT response; check trackers or network",
                    MAGNET_METADATA_TIMEOUT.as_secs()
                );
                log_info!("[BT] task={} {}", short_id(&task_id), &msg);
                return Err(DownloadError::Other(msg));
            }

            tokio::select! {
                biased;
                result = &mut add_handle => {
                    let resp = result
                        .map_err(|e| DownloadError::Other(format!("BT add task panicked: {e}")))?
                        .map_err(|e| DownloadError::Other(format!("BT add torrent failed: {e:#}")))?;
                    let h = match resp {
                        AddTorrentResponse::Added(_id, handle) => {
                            log_info!("[BT] task={} torrent added, id={}", short_id(&task_id), _id);
                            shared_bt.register_torrent_id(_id, &task_id).await;
                            handle
                        }
                        AddTorrentResponse::AlreadyManaged(_id, handle) => {
                            // 竞态兜底：add 前的同 hash 探测未命中，但 add
                            // 期间（磁力元数据解析窗口）另一任务抢先添加了
                            // 同一种子。与 add 前探测同一套处理；owner ==
                            // 本任务则是会话残留自身条目的恢复场景，直接
                            // 拿回句柄继续。
                            let owner = shared_bt
                                .task_for_torrent(_id)
                                .await
                                .unwrap_or_else(|| "unknown".to_string());
                            if owner == task_id {
                                log_info!(
                                    "[BT] task={} reclaiming own session entry (id={})",
                                    short_id(&task_id),
                                    _id
                                );
                                // 迁目录后会话里可能还留着写旧目录的自身条目。目录不一致就删掉重加，
                                // 避免 AlreadyManaged 把下载写回旧 staging。
                                readd_if_output_folder_mismatch(
                                    &session,
                                    &shared_bt,
                                    handle,
                                    &stage_dir,
                                    &stage_dir_str,
                                    &selection_strategy,
                                    upload_limit_bps,
                                    &torrent_source,
                                    &task_id,
                                    &cancelled,
                                )
                                .await?
                            } else {
                                log_info!(
                                    "[BT] task={} torrent already managed by task={} (id={}), rejecting duplicate",
                                    short_id(&task_id),
                                    short_id(&owner),
                                    _id
                                );
                                if stage_dir_has_real_data(&stage_dir) {
                                    return Err(torrent_in_use());
                                }
                                // Clean up the pre-created staging dir (it's empty/useless).
                                if let Err(error) = std::fs::remove_dir_all(&stage_dir)
                                    && error.kind() != std::io::ErrorKind::NotFound
                                {
                                    log_warn!("[BT] staging residue cleanup failed for {}: {}", &stage_dir.display(), error);
                                }
                                return Err(DownloadError::DuplicateTorrent { owner_id: owner });
                            }
                        }
                        AddTorrentResponse::ListOnly(_) => {
                            return Err(DownloadError::Other(
                                "torrent returned list_only response".into(),
                            ));
                        }
                    };
                    break h;
                }
                _ = tokio::time::sleep(Duration::from_secs(2)) => {
                    log_info!("[BT] task={} still resolving metadata...", short_id(&task_id));
                    if progress_tx
                        .send(ProgressUpdate {
                            task_id: task_id.clone(),
                            downloaded_bytes: 0,
                            total_bytes: 0,
                            status: STATUS_PREPARING,
                            error_message: String::new(),
                            file_name: String::new(),
                            segment_details: None,
                            ..Default::default()
                        })
                        .await.is_err()
                    {
                        tracing::debug!("BT progress receiver closed during shutdown");
                        return Err(DownloadError::Cancelled);
                    }
                }
            }
        };
        // Cache the handle for future pause/resume cycles.
        shared_bt.store_handle(&task_id, h.clone()).await;
        h
    };

    // 缓存句柄若从未经过选择确认（如元数据窗口内暂停后由 add 闭包保留的已暂停
    // 句柄），不能按「已确认选择的恢复」跳过对话框。
    let had_existing_handle = if had_existing_handle && !skip_file_selection {
        !matches!(db.load_bt_selected_files(&task_id).await, Ok(None))
    } else {
        had_existing_handle
    };

    // -----------------------------------------------------------------------
    // Phase 3: Metadata resolved — extract name & total size, start tracking
    // -----------------------------------------------------------------------

    let stats = handle.stats();
    let total_bytes = stats.total_bytes as i64;
    let resolved_name = handle.name().unwrap_or_else(|| {
        if dn_name.is_empty() {
            format!("BT_{}", short_id(&task_id))
        } else {
            dn_name.clone()
        }
    });

    log_info!(
        "[BT] task={} metadata resolved: name={}, total={} bytes",
        short_id(&task_id),
        &resolved_name,
        total_bytes
    );

    // Extract file layout info, piece count, and piece length from torrent metadata.
    // These are immutable after metadata resolution, so we cache them once.
    let (file_offsets, total_pieces, piece_length) = handle
        .with_metadata(|meta| {
            let offsets: Vec<(u64, u64)> = meta
                .file_infos
                .iter()
                .map(|fi| (fi.offset_in_torrent, fi.len))
                .collect();
            let pieces = meta.lengths().total_pieces();
            let piece_len = i64::from(meta.lengths().default_piece_length());
            (offsets, pieces, piece_len)
        })
        .unwrap_or((Vec::new(), 0, 0));

    log_info!(
        "[BT] task={} files={}, total_pieces={}",
        short_id(&task_id),
        file_offsets.len(),
        total_pieces,
    );

    // -----------------------------------------------------------------------
    // Phase 3.5: Send file list to the host and wait for user file selection.
    // -----------------------------------------------------------------------

    // Count files for potential fallback (select-all).
    let file_count = handle
        .with_metadata(|meta| meta.file_infos.len())
        .unwrap_or(0);

    // -----------------------------------------------------------------------
    // Phase 3.5 — File selection.
    //
    // Three paths:
    //
    // R) Resume with existing in-memory handle (same app session):
    //    librqbit already has the correct update_only_files state.
    //    Skip everything — no DB read, no signal, no dialog.
    //    Use a full-range placeholder so update_only_files is NOT called.
    //
    // A) Pre-selected indices provided (new-download dialog OR DB-restored):
    //    The user's selection is already known.  Apply it via update_only_files
    //    so librqbit downloads only the chosen files (needed when re-adding
    //    after app restart because the fresh session starts with all files).
    //    No dialog shown.
    //
    // B) No pre-selection (first-time magnet link with no prior choice):
    //    Send BtFilesInfo to the host so the file-selection dialog is shown.
    //    Persist the confirmed selection to DB so future resumes use Path A.
    //    Poll until the user confirms or the task is cancelled.
    // -----------------------------------------------------------------------

    // ---- 对话框期间暂停(防「全部文件」抢跑)----------------------------
    // 交互式选择是 post-add 应用的,而 add 后 librqbit 立即按「全部文件」
    // 开始下载:用户浏览大种子文件列表的几分钟里,未选文件的数据白下
    // (带宽 + staging 磁盘)。Path B 弹框前把 torrent 暂停,选择应用后恢复。
    // 只暂停已转 Live 的种子:Initializing 期间 librqbit 接受 pause 但做法是
    // 中止初检,种子停在 Initializing 且无检查在跑,随后 post-add 的
    // `apply_only_files_after_init` 会永远等不到初检结束(部分选择 / 种子含
    // padding 文件时必经此路,表现为「准备中」卡死、手动暂停再继续才恢复)。
    // 故初检期间放到后台短退避重试,不阻塞对话框弹出;始终未转 Live 则退回
    // 旧行为(边选边下)。
    // 状态机:0=尝试中, 1=已暂停, 2=结束(需恢复), 3=结束(保持暂停,用户取消)。
    const DIALOG_PAUSE_TRYING: u8 = 0;
    const DIALOG_PAUSE_PAUSED: u8 = 1;
    const DIALOG_PAUSE_DONE_RESUME: u8 = 2;
    const DIALOG_PAUSE_DONE_KEEP: u8 = 3;
    let dialog_pause_state = Arc::new(AtomicU8::new(DIALOG_PAUSE_TRYING));
    let selected_indices: Vec<i32> = if had_existing_handle {
        // Path R — in-memory handle reused, librqbit state intact.
        log_info!(
            "[BT] task={} resumed from existing handle, skipping file selection",
            short_id(&task_id)
        );
        (0..file_count as i32).collect()
    } else if skip_file_selection {
        // Path S — user previously confirmed "all files"; DB recorded this.
        // librqbit defaults to downloading everything after re-add, which is
        // exactly what we want — no update_only_files call needed.
        // Use a full-range vec so the len == file_count guard skips the call.
        log_info!(
            "[BT] task={} skip_file_selection=true, downloading all files (no dialog)",
            short_id(&task_id)
        );
        (0..file_count as i32).collect()
    } else if !pre_selected_indices.is_empty() {
        // Path A — partial selection already known (new-download dialog or DB restore).
        log_info!(
            "[BT] task={} using pre-selected {} file(s) (no dialog)",
            short_id(&task_id),
            pre_selected_indices.len()
        );
        pre_selected_indices
    } else {
        // Path B — no pre-selection: build file list and send to the host.
        // Filter out BEP-47 padding files — they are an implementation detail
        // and must not be shown to the user.  We keep the true meta index
        // (idx from enumerate) so that the indices forwarded to
        // update_only_files always refer to the correct meta.file_infos slot.
        let bt_files: Vec<BtFileEntry> = handle
            .with_metadata(|meta| {
                meta.file_infos
                    .iter()
                    .enumerate()
                    .filter(|(_, fi)| !fi.attrs.padding)
                    .map(|(idx, fi)| BtFileEntry {
                        index: idx as i32,
                        path: torrent_wire_path(&fi.relative_filename),
                        size: fi.len as i64,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        // 暂停若落在元数据等待循环两次检查之间而 add 同时完成，任务会带着取消态走到这里。
        // 这时再询问只会挂出一个无主的对话框（宿主可以不设上限地等），按「暂停期间未作答」
        // 处理：丢弃未确认选择的句柄，恢复时重新 add 并重新询问。从这里到宿主登记请求之间
        // 没有 await。
        if cancelled.load(Ordering::SeqCst) {
            log_info!(
                "[BT] task={} paused before file selection → not asking",
                short_id(&task_id)
            );
            shared_bt.delete_task(&task_id, false).await?;
            return Err(DownloadError::Cancelled);
        }

        {
            let state = dialog_pause_state.clone();
            let session = session.clone();
            let handle = handle.clone();
            let tid = task_id.clone();
            let cancelled = cancelled.clone();
            tokio::spawn(async move {
                for _ in 0..20u8 {
                    if state.load(Ordering::SeqCst) != DIALOG_PAUSE_TRYING
                        || cancelled.load(Ordering::SeqCst)
                    {
                        return;
                    }
                    // 初检中不暂停(见上方状态机注释),等转 Live 后再试。
                    if handle.live().is_some() && session.pause(&handle).await.is_ok() {
                        // 主流程已越过选择阶段(CAS 失败)则按其意图回滚/保留,
                        // 绝不把任务卡在意外的暂停态。
                        match state.compare_exchange(
                            DIALOG_PAUSE_TRYING,
                            DIALOG_PAUSE_PAUSED,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        ) {
                            Ok(_) => {
                                log_info!(
                                    "[BT] task={} paused during file-selection dialog",
                                    short_id(&tid)
                                );
                            }
                            Err(DIALOG_PAUSE_DONE_RESUME) => {
                                if let Err(error) = session.unpause(&handle).await {
                                    log_error!(
                                        "[BT] task={} file-selection pause rollback failed: {error:#}",
                                        short_id(&tid)
                                    );
                                }
                            }
                            Err(_) => {}
                        }
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            });
        }

        log_info!(
            "[BT] task={} requesting file selection ({} files) via HostSelection...",
            short_id(&task_id),
            file_count
        );

        // `timeout: None` 保留现状"无限等待"语义——由 HostSelection 的具体
        // 实现(各宿主 daemon 内的 HostSelection 实现)决定是否在内部包一个
        // 较长但有限的超时,engine 侧不臆断产品行为。
        //
        // 询问与取消信号竞争：宿主可以不设上限地等（daemon 关闭「自动选择默认项」），
        // 暂停 / 删除不能指望对方答复或超时才结束——否则任务停在「准备中」、暂停帧
        // 要等 TaskDone 才发，恢复也被挡住。取消时丢弃询问 future（宿主据此撤销待选项
        // 并通知客户端关闭对话框），按「暂停期间未作答」处理：摘掉句柄，恢复时重新 add
        // 并重新询问。答复与取消同时就绪时优先答复，交给下面「暂停期间已作答」落库。
        let outcome = tokio::select! {
            biased;
            outcome = selector.select_bt_files(&task_id, &bt_files, &save_dir, None) => outcome,
            () = cancel_token.cancelled() => {
                log_info!(
                    "[BT] task={} paused during file selection → withdrawing the request",
                    short_id(&task_id)
                );
                dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
                shared_bt.delete_task(&task_id, false).await?;
                return Err(DownloadError::Cancelled);
            }
        };
        match &outcome {
            SelectionOutcome::UserChose(choice) => {
                log_info!(
                    "[BT] task={} file selection received: {:?} save_dir={:?}",
                    short_id(&task_id),
                    choice.indices,
                    choice.save_dir
                );
            }
            SelectionOutcome::TimedOutDefaulted(choice) => {
                log_info!(
                    "[BT] task={} file selection timed out, defaulting to {:?} save_dir={:?}",
                    short_id(&task_id),
                    choice.indices,
                    choice.save_dir
                );
            }
            SelectionOutcome::NoSelectorConfigured(choice) => {
                log_info!(
                    "[BT] task={} no selector configured, defaulting to {:?} save_dir={:?}",
                    short_id(&task_id),
                    choice.indices,
                    choice.save_dir
                );
            }
        }
        // 用户在选择窗改了名字：先落库（恢复、迁目录重跑都从库里读），再用于本次完成落盘。
        if let SelectionOutcome::UserChose(choice) = &outcome
            && choice.indices.first().copied() != Some(-1)
            && let Some(name) = accepted_custom_name(choice.custom_name.as_deref())
        {
            if let Err(error) = db.save_bt_custom_name(&task_id, &name).await {
                dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
                discard_failed_bt_selection(&shared_bt, &task_id).await;
                return Err(error.into());
            }
            custom_name = name;
        }
        if cancelled.load(Ordering::SeqCst) {
            // 暂停期间用户已作答：选择必须落库，且丢弃尚未应用 only_files 的
            // 句柄，使恢复经 AtAdd 重新 add 并遵循该选择（否则 Path R 会下载全部）。
            // 若同时改了保存目录，走与正常迁目录相同的落库（先建目录，成功后才摘会话、
            // 改库、清旧 staging），但不在取消态下开跑。目录非法或建目录失败则不落选择，
            // 下次重新弹窗，避免静默下回旧目录。
            dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
            if let SelectionOutcome::UserChose(choice) = &outcome
                && choice.indices.first().copied() != Some(-1)
                && choice.indices.iter().any(|&index| index >= 0)
            {
                if let Some(requested) = choice.save_dir.as_deref()
                    && save_dirs_differ(&save_dir, requested).await
                {
                    let source = source_with_resolved_metadata(&handle, torrent_source);
                    // 本分支任务已处于取消态；`relocate_bt_save_dir` 见到取消会在落库前直接
                    // 退出，所以这里给它一个未取消的标志，让位置与选择照常落库，下面再按取消返回。
                    let not_cancelled = AtomicBool::new(false);
                    match relocate_bt_save_dir(
                        &task_id,
                        &save_dir,
                        requested,
                        &choice.indices,
                        file_count,
                        &db,
                        sink.as_ref(),
                        &shared_bt,
                        &session,
                        source,
                        &not_cancelled,
                    )
                    .await
                    {
                        Ok(_) => return Err(DownloadError::Cancelled),
                        Err(error) => {
                            if !matches!(error, DownloadError::Cancelled) {
                                log_info!(
                                    "[BT] task={} paused during selection; save directory change not applied ({error:#}), dialog will return",
                                    short_id(&task_id)
                                );
                            }
                            // 落库前失败：库未改，不写选择。落库后才取消：位置与选择已写入。
                            // 句柄若还在则丢掉，避免 Path R 下全部文件。
                            shared_bt.delete_task(&task_id, false).await?;
                            return Err(DownloadError::Cancelled);
                        }
                    }
                }
                let is_all = choice.indices.len() >= file_count;
                let indices_to_save: &[i32] = if is_all { &[] } else { &choice.indices };
                if let Err(error) = db
                    .save_bt_selected_files(&task_id, indices_to_save, is_all)
                    .await
                {
                    discard_failed_bt_selection(&shared_bt, &task_id).await;
                    return Err(error.into());
                }
            }
            shared_bt.delete_task(&task_id, false).await?;
            return Err(DownloadError::Cancelled);
        }
        let choice = outcome.into_inner();
        if choice.indices.first().copied() != Some(-1)
            && let Some(requested) = choice.save_dir.as_deref()
            && save_dirs_differ(&save_dir, requested).await
        {
            // 后台暂停任务若已 pause，KEEP 让它停在暂停态后随 delete 一起消失，
            // 不会在删除后把种子 unpause 回来。
            dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
            let source = source_with_resolved_metadata(&handle, torrent_source);
            return relocate_bt_save_dir(
                &task_id,
                &save_dir,
                requested,
                &choice.indices,
                file_count,
                &db,
                sink.as_ref(),
                &shared_bt,
                &session,
                source,
                &cancelled,
            )
            .await;
        }
        choice.indices
    };

    // Persist the confirmed selection to DB immediately so that future
    // resumes (including across app restarts) bypass the file-selection
    // dialog entirely.  We only persist when the selection came from user
    // interaction (Path B) or was pre-supplied (Path A when !had_existing_handle).
    // Path R (had_existing_handle) skips this because selected_indices is a
    // placeholder full-range vec and the real selection is already in the DB.
    // Persist the confirmed selection so future resumes skip the dialog.
    // Skip when:
    //   - had_existing_handle: DB already has the right value from the first run.
    //   - skip_file_selection: already persisted as "all", no change needed.
    //   - selected_indices starts with -1: user cancelled, leave DB empty so
    //     the dialog reappears on next resume (user can pick again).
    if !had_existing_handle && !skip_file_selection && selected_indices.first().copied() != Some(-1)
    {
        let is_all = selected_indices.len() >= file_count;
        let indices_to_save: &[i32] = if is_all { &[] } else { &selected_indices };
        if let Err(error) = db
            .save_bt_selected_files(&task_id, indices_to_save, is_all)
            .await
        {
            // Stop the dialog's background pause attempt without unpausing a
            // handle whose user selection was never committed.
            dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
            discard_failed_bt_selection(&shared_bt, &task_id).await;
            return Err(error.into());
        }
        log_info!(
            "[BT] task={} persisted file selection ({}/{} files, is_all={}) to DB",
            short_id(&task_id),
            selected_indices.len(),
            file_count,
            is_all
        );
    }

    // [-1] is the sentinel sent by the client when the user explicitly cancels the
    // file selection dialog.  Pause the task (status=2) so the user can
    // resume it later and pick files again, rather than leaving it in an
    // ambiguous state or marking it as error.
    // 用户取消(-1)会走暂停归宿:叫停对话框暂停尝试并**保持**暂停态
    // (下面的 pause_task 与 spawn 侧已成功的 pause 目标一致)。
    if selected_indices.first().copied() == Some(-1) {
        dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
    }
    if selected_indices.first().copied() == Some(-1) {
        log_info!(
            "[BT] task={} file selection cancelled by user → pausing",
            short_id(&task_id)
        );
        // Drop the unconfirmed handle before the manager declares the task paused.
        shared_bt.delete_task(&task_id, false).await?;
        return Err(DownloadError::SelectionCancelled);
    }

    // If the selection is empty or holds no valid (non-negative) index — e.g. a
    // corrupt persisted `[-2]`; the `-1` cancel sentinel already returned above —
    // fall back to all files rather than applying an empty only_files that would
    // download nothing (#90).
    let selected_indices = if selected_indices.iter().all(|&i| i < 0) {
        (0..file_count as i32).collect::<Vec<_>>()
    } else {
        selected_indices
    };

    // Path R (had_existing_handle) yields selected_indices.len() == file_count,
    // so this block is skipped — librqbit already has the right state.
    if selected_indices.len() < file_count {
        match selection_strategy {
            // Already applied at add time (#90); skip the post-add update.
            BtSelectionStrategy::AtAdd(_) => {
                log_info!(
                    "[BT] task={} file selection ({} file(s)) applied at add time — skipping post-add update_only_files",
                    short_id(&task_id),
                    selected_indices.len()
                );
            }
            // Dialog selection known only post-add: wait out Initializing, then apply (#90).
            BtSelectionStrategy::All | BtSelectionStrategy::PostAdd => {
                let _local_work = crate::transfer_activity::LocalWorkGuard::new(sink.clone());
                let only: HashSet<usize> = selected_indices
                    .iter()
                    .copied()
                    .filter(|&i| i >= 0)
                    .map(|i| i as usize)
                    .collect();
                if apply_only_files_after_init(
                    &session,
                    &handle,
                    &only,
                    &task_id,
                    &cancelled,
                    &db,
                    sink.as_ref(),
                )
                .await
                {
                    log_info!(
                        "[BT] task={} file selection applied post-add ({} file(s))",
                        short_id(&task_id),
                        only.len()
                    );
                } else if cancelled.load(Ordering::SeqCst) {
                    // Drop the handle with unapplied only_files so resume re-adds via AtAdd.
                    shared_bt.delete_task(&task_id, false).await?;
                    return Err(DownloadError::Cancelled);
                } else {
                    // Surface the failure instead of silently downloading unselected
                    // files (#90); mirrors the other fatal BT setup error paths.
                    let msg = format!(
                        "failed to apply file selection ({} file(s)) after librqbit init",
                        only.len()
                    );
                    log_info!("[BT] task={} {}", short_id(&task_id), &msg);
                    shared_bt.delete_task(&task_id, false).await?;
                    // Pause landed during teardown — keep status=2 (the bad
                    // handle is already gone; resume re-adds with AtAdd).
                    if cancelled.load(Ordering::SeqCst) {
                        log_info!(
                            "[BT] task={} cancelled during selection-failure teardown → keeping paused state",
                            short_id(&task_id)
                        );
                        return Err(DownloadError::Cancelled);
                    }
                    return Err(DownloadError::Other(msg));
                }
            }
        }
    }

    // 结束对话框暂停:已暂停则恢复下载;仍在尝试中则叫停(spawn 侧 CAS
    // 失败会按 DONE_RESUME 自行回滚)。用户取消路径在上面已 return。
    if dialog_pause_state.swap(DIALOG_PAUSE_DONE_RESUME, Ordering::SeqCst) == DIALOG_PAUSE_PAUSED {
        match session.unpause(&handle).await {
            Ok(()) => {
                log_info!(
                    "[BT] task={} resumed after file selection",
                    short_id(&task_id)
                );
            }
            Err(e) => {
                log_info!(
                    "[BT] task={} unpause after file selection failed: {e:#} — continuing",
                    short_id(&task_id)
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Snapshot the relative paths and expected lengths of selected non-padding files.
    //
    // This is the SOLE source of truth for the completion-time move:
    //   - Path R (had_existing_handle): `selected_indices` is a (0..file_count)
    //     placeholder.  Load the real selection from DB.
    //   - Path S (skip_file_selection): `selected_indices` is (0..file_count)
    //     meaning "all" — already correct.
    //   - Path A / Path B: `selected_indices` is the real user choice.
    // -----------------------------------------------------------------------
    let true_selection: Vec<i32> = if had_existing_handle {
        match db.load_bt_selected_files(&task_id).await? {
            Some(v) if v.is_empty() => (0..file_count as i32).collect(), // "all" sentinel
            Some(v) => v,
            None => (0..file_count as i32).collect(), // never confirmed → all
        }
    } else {
        selected_indices.clone()
    };
    let (selected_files, non_padding_count, is_multi_file_torrent) =
        completion_plan(&handle, &true_selection);
    let all_selected = !selected_files.is_empty() && selected_files.len() == non_padding_count;
    log_info!(
        "[BT] task={} completion plan: {} selected file(s), all_selected={}, non_padding_total={}, multi_file_meta={}",
        short_id(&task_id),
        selected_files.len(),
        all_selected,
        non_padding_count,
        is_multi_file_torrent
    );

    // Recompute total_bytes based on selected files only for accurate progress display.
    let total_bytes = {
        let selected_total: i64 = handle
            .with_metadata(|meta| {
                // 用 true_selection(从 DB 载入的真实选择)而非 selected_indices
                // (Path R 同会话续传时被置为全量占位 0..file_count),否则部分选择
                // 续传会把 total_bytes 误算成所有文件之和,导致进度百分比与 DB 元数据错误。
                true_selection
                    .iter()
                    .filter_map(|&i| meta.file_infos.get(i as usize))
                    .map(|fi| fi.len as i64)
                    .sum()
            })
            .unwrap_or(total_bytes);
        if selected_total > 0 && selected_total <= total_bytes {
            selected_total
        } else {
            total_bytes
        }
    };

    db.update_task_file_info(&task_id, &resolved_name, total_bytes)
        .await?;
    // Don't clobber a pause (status=2) that landed during the awaits above.
    if cancelled.load(Ordering::SeqCst) {
        log_info!(
            "[BT] task={} cancelled before downloading-status write → keeping paused state",
            short_id(&task_id)
        );
        return Err(DownloadError::Cancelled);
    }
    crate::downloader::enter_run_phase(&db, &task_id, STATUS_DOWNLOADING).await?;

    // Notify the host of the transition to "downloading" with resolved info
    let init_progress = stats.progress_bytes as i64;
    let init_pieces = stats
        .live
        .as_ref()
        .map(|l| l.snapshot.downloaded_and_checked_pieces)
        .unwrap_or(0);
    if progress_tx
        .send(ProgressUpdate {
            task_id: task_id.clone(),
            downloaded_bytes: init_progress,
            download_baseline: Some(init_progress),
            total_bytes,
            status: STATUS_DOWNLOADING,
            error_message: String::new(),
            file_name: resolved_name.clone(),
            segment_details: Some(build_bt_segments(
                total_bytes,
                init_progress,
                &stats.file_progress,
                &file_offsets,
                total_pieces,
                init_pieces,
            )),
            runtime: Some(bt_runtime(
                &task_id,
                total_bytes,
                stats.live.as_ref().map(|l| l.snapshot.peer_stats.live),
            )),
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("BT progress receiver closed during shutdown");
        return Err(DownloadError::Cancelled);
    }

    // -----------------------------------------------------------------------
    // Phase 4: Download progress loop
    // -----------------------------------------------------------------------
    if let Some(ready) = selection_ready {
        ready.store(true, Ordering::Release);
    }

    let mut last_report = Instant::now();
    let mut last_db_save = Instant::now();
    let mut display_progress = BtDisplayProgress::default();
    // Throttle the verbose progress log line: logging on every 500ms poll
    // floods the log file with megabytes of near-identical lines on long
    // downloads.  Log immediately on state transitions, otherwise emit a
    // periodic summary at PROGRESS_LOG_INTERVAL.
    let mut last_progress_log: Option<Instant> = None;
    let mut last_logged_status: i32 = -1;
    let mut previous_connections = None;
    let pex_allowed = handle
        .with_metadata(|metadata| !metadata.info.info().private)
        .ok();
    let mut initialization_work = None;

    loop {
        // Check cancellation — the manager layer (pause_task / cancel_task)
        // is responsible for calling session.pause() on the torrent handle,
        // so we only need to exit the loop here.  This avoids a double-pause
        // race where both the inner loop and the manager call session.pause().
        if cancelled.load(Ordering::SeqCst) {
            log_info!(
                "[BT] task={} cancelled → exiting download loop",
                short_id(&task_id)
            );
            return Err(DownloadError::Cancelled);
        }

        let stats = handle.stats();
        if matches!(
            stats.state,
            librqbit::TorrentStatsState::Initializing { .. }
        ) {
            initialization_work
                .get_or_insert_with(|| crate::transfer_activity::LocalWorkGuard::new(sink.clone()));
        } else {
            initialization_work = None;
        }
        // Guard: if this is the very first iteration of the loop (i.e. the
        // torrent just came back from add_torrent / AlreadyManaged + unpause)
        // and librqbit hasn't transitioned to Live yet, spin-wait up to 1s
        // instead of treating the transient Paused state as a cancellation.
        // This closes the race window where unpause() is called but the
        // state machine hasn't updated before we read stats below.
        let is_paused_state = matches!(stats.state, librqbit::TorrentStatsState::Paused);
        if is_paused_state && !cancelled.load(Ordering::SeqCst) {
            // Only spin on the very first poll (before any progress has been
            // reported) to avoid masking a genuine post-pause state.
            if stats.progress_bytes == 0 && stats.total_bytes > 0 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue; // re-check stats on next iteration
            }
        }
        let checked_progress = stats.progress_bytes as i64;
        let total = if stats.total_bytes > 0 {
            stats.total_bytes as i64
        } else {
            total_bytes
        };

        // Surface fetched_bytes only while no piece is verified yet (capped
        // below one piece), holding that provisional floor until checked
        // progress catches up so a short tail piece verifying first cannot
        // jump progress backward.
        let fetched = stats
            .live
            .as_ref()
            .map(|l| l.snapshot.fetched_bytes as i64)
            .unwrap_or(0);
        let progress = display_progress.update(
            checked_progress,
            fetched,
            total,
            piece_length,
            stats.finished,
        );

        // Check for error — but ONLY when the torrent is not in Paused state.
        //
        // Race window: pause_task() calls entry.token.cancel() then session.pause().
        // Between those two calls the progress loop may wake up, see cancelled=false
        // (the AtomicBool watcher fires on the next await), and read stats while
        // librqbit is transitioning through its internal states.  During that
        // transition stats.state can transiently be Error before settling on Paused,
        // which would cause us to report STATUS_ERROR and write status=4 to the DB
        // even though the user only asked to pause.
        //
        // Guarding on `!cancelled` is sufficient for the common case, but the
        // watcher task fires asynchronously so there is still a narrow window where
        // cancelled=false while the session is already shutting down.  The additional
        // `stats.state != Paused` guard eliminates that window: a torrent that
        // librqbit has already placed in the Paused state cannot be in error.
        if let Some(ref err) = stats.error {
            // If we are already cancelled (pause/cancel in progress), or the
            // torrent state is Paused, do not treat this as a hard error —
            // exit cleanly as Cancelled so the manager keeps status=2.
            if cancelled.load(Ordering::SeqCst) || is_paused_state {
                log_info!(
                    "[BT] task={} stats.error='{}' ignored — task is being paused/cancelled",
                    short_id(&task_id),
                    err
                );
                return Err(DownloadError::Cancelled);
            }
            let msg = format!("BT error: {err}");
            tracing::debug!(task_id = short_id(&task_id), "BT transfer attempt failed");
            return Err(DownloadError::Other(msg));
        }

        // Check if finished
        if stats.finished {
            // 与「改文件优先级」互斥地确认：下载期间用户可能改过选择，收尾（校验 / 搬移 /
            // 边车）一律按进入收尾这一刻句柄上的选择与总量来做，此后的改动被拒绝。
            let Some(finishing) = shared_bt.begin_finishing(&task_id, &handle).await else {
                continue;
            };
            let _local_work = crate::transfer_activity::LocalWorkGuard::new(sink.clone());
            let stats = handle.stats();
            let total = if stats.total_bytes > 0 {
                stats.total_bytes as i64
            } else {
                total_bytes
            };
            let progress = display_progress.update(
                stats.progress_bytes as i64,
                stats.progress_bytes as i64,
                total,
                piece_length,
                stats.finished,
            );
            let true_selection =
                current_selection(&handle).unwrap_or_else(|| true_selection.clone());
            let (selected_files, non_padding_count, is_multi_file_torrent) =
                completion_plan(&handle, &true_selection);
            let all_selected =
                !selected_files.is_empty() && selected_files.len() == non_padding_count;
            log_info!(
                "[BT] task={} finished! total={}, {} selected file(s), all_selected={}",
                short_id(&task_id),
                total,
                selected_files.len(),
                all_selected
            );

            // Capture the live upload counter so the UI can keep showing upload
            // speed while we verify/move pieces. librqbit is still active and
            // seeding during this phase.
            let uploaded_bytes = stats
                .live
                .as_ref()
                .map(|l| l.snapshot.uploaded_bytes as i64)
                .unwrap_or(0);

            // BT 数据已全部下完，但校验与 staging→save_dir 搬移尚未开始，任务
            // 仍未进终态——这正是 aria2 `onBtDownloadComplete` 通知对应的时刻。
            // 立即补发一条带 `bt_data_finished` 标记的进度（progress_reporter
            // 侧按 task_id 去重并绕过节流）。
            if progress_tx
                .send(ProgressUpdate {
                    task_id: task_id.clone(),
                    downloaded_bytes: progress,
                    total_bytes: total,
                    status: STATUS_DOWNLOADING,
                    bt_data_finished: true,
                    uploaded_bytes,
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("BT progress receiver closed during shutdown");
                return Err(DownloadError::Cancelled);
            }

            let final_total = if total > 0 { total } else { progress };
            // 注意:此处**不再**无条件写 STATUS_COMPLETED。BT 数据此刻仍在 staging
            // 目录,只有当下面的移动循环把所有选中文件成功落到 save_dir 后,才返回
            // 完成;否则返回 Err,避免"未真正落盘的任务"显示为已完成
            // (BUG-BT-COMPLETE-BEFORE-MOVE)。
            // progress / total_bytes 只记录已下载字节数,与完成与否无关,可先写。
            db.update_task_progress(&task_id, final_total).await?;
            db.update_task_total_bytes(&task_id, final_total).await?;

            // Build fully-completed segments — used in the single STATUS_COMPLETED
            // signal sent after the staging-dir move is resolved.
            let finished_segs = build_bt_segments(
                final_total,
                final_total,
                &stats.file_progress,
                &file_offsets,
                total_pieces,
                total_pieces as u64,
            );

            // Download complete.
            //
            // Move the user-selected files from the staging directory into
            // save_dir.  The move is driven by `selected_files` (a snapshot
            // of `meta.file_infos[i].relative_filename` + len for selected indices,
            // taken right after the user confirmed the file selection).
            //
            // We send the single STATUS_COMPLETED signal AFTER the move so
            // that the file_name field already reflects the true disk name.
            let save_path = PathBuf::from(&save_dir);
            let stage_dir = bt_stage_dir(&save_dir, &task_id);

            #[cfg(windows)]
            let mut wrote_sidecar = false;
            let has_staging = stage_dir.exists();
            let completion = if !has_staging {
                // No staging dir at all — resumed download that was already
                // moved in a previous session, or existing_handle path where
                // output_folder == save_dir.  The DB file_name is already
                // correct; just return resolved_name for the signal.
                (resolved_name.clone(), true, None, Vec::new())
            } else {
                let sentinel_key = format!("bt_completion_top_{}", task_id);
                let flat_key = format!("bt_completion_flat_{task_id}");
                let info_hash = handle.info_hash().as_string();
                // 「文件已存在时」全局行为(config `file_exists_behavior`,默认
                // rename):完成时实时读库(对齐 bt_seed_enabled 先例),用户下载
                // 途中切换也能生效。overwrite 时 fresh dedup 仅对磁盘上已存在的
                // 普通最终文件保留原名,移动前删除旧文件;temp/claimed 照旧改名。
                let allow_overwrite = db
                    .get_config("file_exists_behavior")
                    .await?
                    .map(|v| v == "overwrite")
                    .unwrap_or(false);
                let planned_completion = {
                    // Serialize dedup-name + sentinel declaration against other
                    // BT task completions sharing this session's save_dir. The
                    // expensive piece verification runs after this guard drops;
                    // the persisted sentinel is the claim that makes concurrent
                    // fresh dedup avoid this top-level name.
                    let _move_guard = shared_bt.lock_completion_move().await;
                    // 完成幂等哨兵:首次尝试把 dedup 选定的顶层名记入 config,
                    // 部分失败重试时复用同名让降级链 merge 进同一 dst,防 fresh
                    // dedup 撞名把数据分裂到 `Name (1)/`(BUG-BT-COMPLETION-SPLIT)。
                    // 锁内读写,与并发同名任务的完成序列全局串行化,无 TOCTOU。
                    let reuse_top = db.get_config(&sentinel_key).await?;
                    // Claim-aware dedup:采集**其他**任务的活跃哨兵名(同
                    // save_dir,小写折叠)。这些名字已被声明但可能尚未在磁盘留下
                    // 足迹(对方首次 move 零足迹失败、等待重试中),fresh dedup 若
                    // 占用它们,对方重试复用哨兵时会 merge 进/覆盖本任务产物
                    // (跨任务哨兵劫持)。锁内读取,与哨兵写入全局串行,无 TOCTOU。
                    let retrying_completion = reuse_top.is_some();
                    let claimed: HashSet<String> = {
                        let mut set = HashSet::new();
                        for (key, value) in db.list_config_with_prefix("bt_completion_top_").await?
                        {
                            let Some(tid) = key.strip_prefix("bt_completion_top_") else {
                                continue;
                            };
                            if tid == task_id {
                                continue;
                            }
                            if let Some(task) = db.load_task_by_id(tid).await?
                                && task.status != STATUS_COMPLETED
                                && task.save_dir == save_dir
                            {
                                set.insert(value.to_lowercase());
                                if let Some(other) = FlatCompletionPaths::load(&db, tid).await? {
                                    set.extend(
                                        other.names.into_values().map(|name| name.to_lowercase()),
                                    );
                                }
                            }
                        }
                        set
                    };
                    let previous_flat = if retrying_completion {
                        FlatCompletionPaths::load(&db, &task_id)
                            .await?
                            .filter(|paths| paths.info_hash == info_hash)
                    } else {
                        None
                    };
                    let flat_paths = previous_flat.as_ref().map(|paths| {
                        paths.retry_paths(&selected_files, &save_path, &stage_dir, &claimed)
                    });
                    let plan = plan_completion_outputs(
                        &db,
                        CompletionLayoutInput {
                            save_dir: &save_path,
                            stage_dir: &stage_dir,
                            selected_files: &selected_files,
                            all_selected,
                            is_multi_file_torrent,
                            custom_name: &custom_name,
                            torrent_root_name: &resolved_name,
                            reuse_top: reuse_top.as_deref(),
                            reuse_flat: flat_paths.as_ref(),
                            allow_overwrite,
                            claimed: &claimed,
                        },
                    )
                    .await;
                    match plan {
                        Ok(Some(PlannedCompletion {
                            layout,
                            overwrite_dsts,
                            leases,
                        })) => {
                            let flat_journal =
                                if !layout.task_owned_container && layout.moves.len() > 1 {
                                    // Record exact destinations before any file escapes staging. The
                                    // parts sidecar is an optional seeding aid, not the retry journal.
                                    let names = selected_files
                                        .iter()
                                        .zip(&layout.moves)
                                        .map(|(file, item)| {
                                            Ok((
                                                file.relative_path.clone(),
                                                item.flat_name()?.into_owned(),
                                            ))
                                        })
                                        .collect::<std::io::Result<_>>()?;
                                    let mut paths = FlatCompletionPaths {
                                        info_hash,
                                        names,
                                        published_files: HashMap::new(),
                                        publishing: HashMap::new(),
                                        direct_storage: None,
                                        private_publications: HashMap::new(),
                                        relocation: None,
                                        move_batch: None,
                                        stage_purge: None,
                                        output_retirement: None,
                                        rejected: HashSet::new(),
                                    };
                                    if let Some(previous) = previous_flat {
                                        paths.published_files = previous.published_files;
                                        paths.rejected = previous.rejected;
                                    }
                                    paths.save(&db, &task_id).await?;
                                    Some(paths)
                                } else {
                                    if previous_flat.is_some() {
                                        db.delete_config(&flat_key).await?;
                                    }
                                    None
                                };
                            if reuse_top.as_deref() != Some(layout.top_level_name.as_str()) {
                                db.set_config(&sentinel_key, &layout.top_level_name).await?;
                            }
                            Ok(Some((
                                layout,
                                retrying_completion,
                                overwrite_dsts,
                                flat_journal,
                                flat_paths,
                                leases,
                            )))
                        }
                        Ok(None) => Ok(None),
                        Err(error) => Err(error),
                    }
                };
                'completion_plan: {
                    match planned_completion {
                        Err(error) => (
                            resolved_name.clone(),
                            false,
                            Some(error.to_string()),
                            Vec::new(),
                        ),
                        Ok(None) => {
                            // Empty selection — should not happen in practice.
                            log_info!(
                                "[BT] task={} completion: empty selection, falling back to resolved_name='{}'",
                                short_id(&task_id),
                                &resolved_name,
                            );
                            (
                                resolved_name.clone(),
                                false,
                                Some("empty file selection".to_owned()),
                                Vec::new(),
                            )
                        }
                        Ok(Some((
                            layout,
                            retrying_completion,
                            overwrite_dsts,
                            mut flat_journal,
                            flat_paths,
                            leases,
                        ))) => {
                            let move_count = layout.moves.len();
                            // 前置预检目标父目录：在跑分钟级的全量 SHA1 校验之前先验证
                            // 目标路径合法且可创建，非法路径/只读卷/权限不足等硬错 0 秒失败（#1349）。
                            let preflight_moves = layout.moves.clone();
                            let preflight_overwrites = overwrite_dsts.clone();
                            let preflight_leases = leases.clone();
                            let preflight_outcome = tokio::task::spawn_blocking(move || {
                                let _leases = preflight_leases;
                                preflight_completion_destinations(
                                    &preflight_moves,
                                    &preflight_overwrites,
                                )
                            })
                            .await;
                            let preflight_created_dirs = match preflight_outcome {
                                Ok(Ok(dirs)) => Ok(dirs),
                                Ok(Err(error)) => Err(error.to_string()),
                                Err(join_err) => {
                                    Err(format!("destination preflight panicked: {join_err}"))
                                }
                            };
                            let preflight_created_dirs = match preflight_created_dirs {
                                Ok(dirs) => dirs,
                                Err(reason) => {
                                    log_info!(
                                        "[BT] task={} completion destination preflight failed: {} — skipping piece verification",
                                        short_id(&task_id),
                                        &reason
                                    );
                                    db.update_task_file_info(
                                        &task_id,
                                        &layout.top_level_name,
                                        final_total,
                                    )
                                    .await?;
                                    break 'completion_plan (
                                        layout.top_level_name,
                                        false,
                                        Some(reason),
                                        leases,
                                    );
                                }
                            };
                            let mut verification_stamps = HashMap::new();
                            let dst_fallback_candidates: HashSet<PathBuf> = if retrying_completion {
                                layout
                                    .moves
                                    .iter()
                                    .filter(|m| {
                                        if let Some(journal) = &flat_journal {
                                            if flat_paths
                                                .as_ref()
                                                .is_some_and(|paths| paths.contains_key(&m.src))
                                                && let Some(stamp) = journal.verification_stamp(m)
                                            {
                                                verification_stamps.insert(m.dst.clone(), stamp);
                                                true
                                            } else {
                                                false
                                            }
                                        } else {
                                            !m.src.exists() && m.dst.exists()
                                        }
                                    })
                                    .map(|m| m.dst.clone())
                                    .collect()
                            } else {
                                HashSet::new()
                            };
                            // BUG-BT-PHANTOM-PIECES: `stats.finished` can lie when
                            // have-bits were restored from a stale `{hash}.bitv`
                            // whose data no longer exists. Re-hash every required
                            // piece before moving. On a completion retry, some
                            // selected files may already have been moved to `dst`
                            // (or copied there while `src` could not be removed);
                            // verify those final files before counting them as a
                            // prior successful move.
                            //
                            // 全量重哈希只在 have-bits 缺乏磁盘依据时才必要：
                            // add 时存在既有位图（采样校验对哈希不匹配宽容）、
                            // 或经缓存句柄跨暂停恢复（暂停期磁盘可能被外部改动
                            // 而内存位图不知情）、或完成重试（需要验证既有 dst
                            // 才能算 PriorSuccess）。首次完成且无上述污点时，
                            // 每个 have 位都来自「全量初检读盘」或「Live 下载的
                            // 写盘后读回 SHA1 校验」，重哈希是纯冗余——大种子
                            // 因此省下分钟级的完成尾巴。
                            let full_verify_needed = retrying_completion
                                || shared_bt.is_fastresume_tainted(&task_id).await;
                            let mut fresh_staging_snapshot: Option<Vec<StagedFileStamp>> = None;
                            let verified_existing_dsts = if !full_verify_needed {
                                log_info!(
                                    "[BT] task={} skipping completion re-hash — every piece was disk-verified in this session",
                                    short_id(&task_id)
                                );
                                HashSet::new()
                            } else if dst_fallback_candidates.is_empty()
                                && shared_bt
                                    .matches_verified_staging(&task_id, &layout.moves)
                                    .await
                            {
                                log_info!(
                                    "[BT] task={} skipping completion re-hash — staging files unchanged since prior verified attempt",
                                    short_id(&task_id)
                                );
                                HashSet::new()
                            } else {
                                shared_bt.clear_verified_staging(&task_id).await;
                                log_info!(
                                    "[BT] task={} verifying {} pieces before completing...",
                                    short_id(&task_id),
                                    total_pieces
                                );
                                let verify_started = Instant::now();
                                match verify_staged_pieces(
                                    handle.clone(),
                                    stage_dir.clone(),
                                    true_selection.clone(),
                                    layout.moves.clone(),
                                    dst_fallback_candidates.clone(),
                                    shared_bt.closing_token(),
                                )
                                .await
                                {
                                    // 会话正在关停：数据没校验完，下次继续时重新校验。
                                    Ok((outcome, _)) if outcome.cancelled => {
                                        cleanup_preflight_dirs(&preflight_created_dirs);
                                        return Err(DownloadError::Cancelled);
                                    }
                                    Ok((outcome, _)) if outcome.bad.is_empty() => {
                                        log_info!(
                                            "[BT] task={} piece verification passed ({} hashed, {} skipped) in {:.1}s",
                                            short_id(&task_id),
                                            outcome.checked,
                                            outcome.skipped,
                                            verify_started.elapsed().as_secs_f64()
                                        );
                                        if dst_fallback_candidates.is_empty() {
                                            let moves_for_snap = layout.moves.clone();
                                            fresh_staging_snapshot =
                                                tokio::task::spawn_blocking(move || {
                                                    capture_staging_snapshot(&moves_for_snap)
                                                })
                                                .await
                                                .ok()
                                                .flatten();
                                        }
                                        dst_fallback_candidates
                                    }
                                    Ok((outcome, rejected)) => {
                                        cleanup_preflight_dirs(&preflight_created_dirs);
                                        if !rejected.is_empty()
                                            && let Some(paths) = &mut flat_journal
                                        {
                                            paths.reject_destinations(&rejected);
                                            paths.save(&db, &task_id).await?;
                                        }
                                        let preview: Vec<u32> =
                                            outcome.bad.iter().take(16).copied().collect();
                                        log_info!(
                                            "[BT] task={} piece verification FAILED: {}/{} pieces bad (first: {:?}) in {:.1}s — clearing fastresume state, bad pieces will be re-downloaded",
                                            short_id(&task_id),
                                            outcome.bad.len(),
                                            total_pieces,
                                            preview,
                                            verify_started.elapsed().as_secs_f64()
                                        );
                                        shared_bt.delete_task(&task_id, false).await?;
                                        let msg = format!(
                                            "BT piece verification failed: {} bad piece(s) — data will be re-checked and re-downloaded",
                                            outcome.bad.len()
                                        );
                                        return Err(DownloadError::Other(msg));
                                    }
                                    Err(error) => {
                                        cleanup_preflight_dirs(&preflight_created_dirs);
                                        // A required disk verification may not be skipped on failure.
                                        return Err(DownloadError::Other(format!(
                                            "BT piece verification failed: {error}"
                                        )));
                                    }
                                }
                            };
                            // parts 边车：记录「选中 file_id → 最终磁盘路径」映射，
                            // 并从 staging 副产物提取跨文件边界 piece 中未选文件的
                            // 字节（这些字节属于已 have 的边界 piece：要么刚被上面
                            // 的全量重哈希验证过，要么在 Live 下载时经写盘后读回
                            // 校验）。重启续种 re-add 依赖它：不再按 torrent 内部
                            // 布局在 save_dir 重建未选文件的 0 字节占位，且边界
                            // piece 校验/上传拿到真实数据；扁平化/去重/重命名后的
                            // 路径也能对上。写失败仅记日志——续种回退到无边车的
                            // 旧行为，不阻塞完成。
                            {
                                let selected_ids: Vec<usize> = handle
                                    .with_metadata(|meta| {
                                        true_selection
                                            .iter()
                                            .filter_map(|&i| {
                                                let idx = usize::try_from(i).ok()?;
                                                let fi = meta.file_infos.get(idx)?;
                                                (!fi.attrs.padding).then_some(idx)
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if selected_ids.len() == layout.moves.len() {
                                    let files_meta = handle.with_metadata(|meta| {
                                        (
                                            meta.lengths().default_piece_length(),
                                            meta.lengths().total_length(),
                                            meta.file_infos
                                                .iter()
                                                .enumerate()
                                                .map(|(index, fi)| {
                                                    crate::bt_partfile::PartsFileMeta {
                                                        relative_path: current_relative_path(
                                                            &handle, meta, index,
                                                        ),
                                                        original_path: fi.relative_filename.clone(),
                                                        len: fi.len,
                                                        offset_in_torrent: fi.offset_in_torrent,
                                                        piece_range: fi.piece_range.clone(),
                                                        padding: fi.attrs.padding,
                                                    }
                                                })
                                                .collect::<Vec<_>>(),
                                        )
                                    });
                                    if let Ok((piece_length, total_length, files)) = files_meta {
                                        let req = crate::bt_partfile::SidecarWriteRequest {
                                            sidecar_path: shared_bt.parts_sidecar_path(&task_id),
                                            info_hash_hex: handle.info_hash().as_string(),
                                            piece_length,
                                            total_length,
                                            files,
                                            selected: selected_ids
                                                .iter()
                                                .copied()
                                                .zip(layout.moves.iter().map(|m| m.dst.clone()))
                                                .collect(),
                                            save_dir: save_path.clone(),
                                            stage_dir: stage_dir.clone(),
                                        };
                                        let result = tokio::task::spawn_blocking(move || {
                                            crate::bt_partfile::write_sidecar(&req)
                                        })
                                        .await;
                                        match result {
                                            Ok(Ok(n)) => {
                                                #[cfg(windows)]
                                                {
                                                    wrote_sidecar = true;
                                                }
                                                log_info!(
                                                    "[BT] task={} parts sidecar written ({} boundary segment(s))",
                                                    short_id(&task_id),
                                                    n
                                                );
                                            }
                                            Ok(Err(e)) => log_info!(
                                                "[BT] task={} parts sidecar write failed: {} — reseed will fall back",
                                                short_id(&task_id),
                                                e
                                            ),
                                            Err(e) => log_info!(
                                                "[BT] task={} parts sidecar write panicked: {}",
                                                short_id(&task_id),
                                                e
                                            ),
                                        }
                                    }
                                } else {
                                    log_info!(
                                        "[BT] task={} parts sidecar skipped: selection/move count mismatch ({} vs {})",
                                        short_id(&task_id),
                                        selected_ids.len(),
                                        layout.moves.len()
                                    );
                                }
                            }
                            // Path leases protect the staging and output paths
                            // throughout the move and DB publication.
                            let CompletionLayout {
                                moves,
                                top_level_name,
                                task_owned_container,
                            } = layout;
                            let flat_artifact_names: Vec<String> = if task_owned_container {
                                Vec::new()
                            } else {
                                moves
                                    .iter()
                                    .skip(1)
                                    .filter_map(|m| {
                                        m.dst
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .map(str::to_owned)
                                    })
                                    .collect()
                            };
                            let tid_for_move = task_id.clone();
                            let db_for_move = db.clone();
                            let runtime = tokio::runtime::Handle::current();
                            let worker_leases = leases.clone();
                            let move_result = tokio::task::spawn_blocking(move || {
                            let _leases = worker_leases;
                            let mut succeeded = 0usize;
                            let mut first_error: Option<String> = None;
                            let mut journal_changed = false;
                            let save_flat = |paths: &FlatCompletionPaths| {
                                runtime
                                    .block_on(paths.save_durable(&db_for_move, &tid_for_move))
                                    .map_err(std::io::Error::other)
                            };
                            if let Some(paths) = &mut flat_journal {
                                let planned = paths.plan_publications(&moves).and_then(|()| {
                                    if paths.publishing.is_empty() {
                                        Ok(())
                                    } else {
                                        // Direct publication may remove the source
                                        // without creating a private intent first.
                                        save_flat(paths)
                                    }
                                });
                                if let Err(error) = planned {
                                    return (0, Some(error.to_string()), None);
                                }
                            }
                            // overwrite 模式:先删规划时点快照到的旧最终文件(仍是
                            // 普通文件才删;已变目录/消失则跳过),给 move 的
                            // create_new 原子占名让路。删除失败不中止——对应 move
                            // 会照旧 AlreadyExists 失败,走既有 ERROR+重试路径。
                            for dst in &overwrite_dsts {
                                if !dst.is_file() {
                                    continue;
                                }
                                match std::fs::remove_file(dst) {
                                    Ok(()) => log_info!(
                                        "[BT] task={} removed existing file '{}' before move (file_exists_behavior=overwrite)",
                                        short_id(&tid_for_move),
                                        dst.display(),
                                    ),
                                    Err(e) => log_info!(
                                        "[BT] task={} failed to remove existing '{}' for overwrite: {}",
                                        short_id(&tid_for_move),
                                        dst.display(),
                                        e,
                                    ),
                                }
                            }
                            for item in &moves {
                                let dst_verified = verified_existing_dsts.contains(&item.dst);
                                let outcome = if let Some(paths) = &mut flat_journal {
                                    let replace = flat_paths
                                        .as_ref()
                                        .and_then(|reuse| reuse.get(&item.src))
                                        .is_some_and(|name| {
                                            item.dst
                                                .file_name()
                                                .is_some_and(|dst| dst == name.as_str())
                                        });
                                    publish_flat_completion_item(
                                        item, paths, verification_stamps.get(&item.dst), replace, &save_flat,
                                    )
                                    .and_then(|outcome| {
                                        if outcome == CompletionMoveOutcome::Moved {
                                            paths.record_published(item)?;
                                            journal_changed = true;
                                        }
                                        Ok(outcome)
                                    })
                                } else {
                                    move_completion_item(
                                        &item.src,
                                        &item.dst,
                                        item.expected_len,
                                        retrying_completion,
                                        task_owned_container,
                                        dst_verified,
                                    )
                                };
                                match outcome {
                                    Ok(CompletionMoveOutcome::Moved) => {
                                        log_info!(
                                            "[BT] task={} moved '{}' → '{}'",
                                            short_id(&tid_for_move),
                                            item.src.display(),
                                            item.dst.display(),
                                        );
                                        succeeded += 1;
                                    }
                                    Ok(CompletionMoveOutcome::PriorSuccess) => {
                                        log_info!(
                                            "[BT] task={} completion: verified dst already exists '{}'; treating as prior successful move",
                                            short_id(&tid_for_move),
                                            item.dst.display(),
                                        );
                                        succeeded += 1;
                                    }
                                    Ok(CompletionMoveOutcome::MissingSource) => {
                                        if first_error.is_none() {
                                            first_error = Some(format!(
                                                "staged file missing: {}",
                                                item.src.display()
                                            ));
                                        }
                                        log_info!(
                                            "[BT] task={} completion: expected staged file missing '{}'",
                                            short_id(&tid_for_move),
                                            item.src.display(),
                                        );
                                    }
                                    Err(e) => {
                                        if first_error.is_none() {
                                            first_error = Some(e.to_string());
                                        }
                                        log_info!(
                                            "[BT] task={} move failed: {} ({})",
                                            short_id(&tid_for_move),
                                            item.src.display(),
                                            e
                                        );
                                    }
                                }
                            }
                            let updated_journal = if journal_changed { flat_journal } else { None };
                            (succeeded, first_error, updated_journal)
                        })
                        .await;
                            // spawn_blocking 内部 panic → JoinError。保守按全部失败处理
                            // (succeeded=0 → all_ok=false → 走 STATUS_ERROR 分支),
                            // 决不会把未落盘任务标成已完成。
                            let (succeeded, first_error, updated_flat_journal) = match move_result {
                                Ok(res) => res,
                                Err(join_err) => {
                                    log_info!(
                                        "[BT] task={} completion move task panicked: {}",
                                        short_id(&task_id),
                                        join_err,
                                    );
                                    (
                                        0,
                                        Some(format!("completion move task panicked: {join_err}")),
                                        None,
                                    )
                                }
                            };
                            if let Some(paths) = updated_flat_journal {
                                paths.save_durable(&db, &task_id).await?;
                            }
                            let all_ok = move_count > 0 && succeeded == move_count;
                            if all_ok {
                                log_info!(
                                    "[BT] task={} all {} selected file(s) moved; top_level='{}'",
                                    short_id(&task_id),
                                    move_count,
                                    &top_level_name,
                                );
                            } else {
                                log_info!(
                                    "[BT] task={} completion: {}/{} files moved — leaving staging dir for recovery",
                                    short_id(&task_id),
                                    succeeded,
                                    move_count,
                                );
                            }
                            // Persist the resolved top-level name so that the UI
                            // and "open file location" agree with what's on disk.
                            db.update_task_file_info(&task_id, &top_level_name, final_total)
                                .await?;
                            // 扁平部分选择落盘为多个顶层文件，DB file_name 只记首个；
                            // 其余登记为产物，「删除任务并删除文件」才能清干净。
                            if all_ok {
                                shared_bt.clear_verified_staging(&task_id).await;
                                db.update_task_directory(&task_id, task_owned_container)
                                    .await?;
                                for name in &flat_artifact_names {
                                    db.add_task_artifact(&task_id, name).await?;
                                }
                            } else if succeeded == 0 {
                                if let Some(snapshot) = fresh_staging_snapshot {
                                    shared_bt.store_verified_staging(&task_id, snapshot).await;
                                }
                            } else {
                                shared_bt.clear_verified_staging(&task_id).await;
                            }
                            (top_level_name, all_ok, first_error, leases)
                        }
                    }
                }
            };
            let (completed_name, all_moves_succeeded, move_failure_reason, completion_paths) =
                completion;

            // 移动失败兜底:数据仍在 staging,绝不能标已完成。
            //
            // 停止做种后 return Err:manager 按失败收尾(并在错误可重试时触发自动重试)。
            // (BUG-BT-COMPLETE-BEFORE-MOVE)
            if !all_moves_succeeded {
                let msg = format_completion_move_error(&stage_dir, move_failure_reason.as_deref());
                log_info!(
                    "[BT] task={} completion move failed: {}",
                    short_id(&task_id),
                    &msg,
                );
                // 仍要停止做种,但保留 staging 供恢复(下方清理已被
                // all_moves_succeeded 守卫,此分支不会删 staging)。
                if let Err(error) = shared_bt.pause_task(&task_id).await {
                    crate::logger::report_error(
                        "BT",
                        "pause after completion move failure",
                        &error,
                    );
                }
                return Err(DownloadError::Other(msg));
            }

            // 全部移动成功:文件确已落到 save_dir,file_name 指向真实存在的磁盘名。
            // 做种状态登记完才返回,manager 随后提交状态 3。

            // The selected layout can be a single file even for multi-file metadata.
            record_completion_kind(&db, &task_id, &save_path.join(&completed_name)).await?;

            // Compute the upload stats that accompany the completed signal.
            let uploaded_bytes = db.get_task_uploaded_bytes(&task_id).await?;
            let completed_uploaded_bytes = stats
                .live
                .as_ref()
                .map(|l| l.snapshot.uploaded_bytes as i64)
                .unwrap_or(uploaded_bytes);
            // 分享率基线必须与 tasks.uploaded_bytes 同尺度（跨会话累计）：
            // 会话计数器在暂停/恢复或跨重启续传后从零重计，直接用它做基线
            // 会把先前会话的上传量算进「做种后分享率」。会话计数器只作
            // last_session_uploaded 的增量基线。
            let uploaded_at_completion = uploaded_bytes.max(completed_uploaded_bytes);

            // Retain the handle in the cache (do NOT call take_handle); the
            // cached handle also lets future delete_task(delete_files=true)
            // reach session.delete.
            shared_bt.store_handle(&task_id, handle.clone()).await;
            let seed_time_base = db.get_task_seeding_time(&task_id).await?;
            db.update_task_uploaded_at_completion(&task_id, uploaded_at_completion)
                .await?;
            // 「完成后自动做种」开关（config `bt_seed_enabled`，默认开）：
            // 完成时实时读库，用户下载途中切换也能生效。关闭时不注册做种
            // 者，直接暂停 torrent 并落 UserStopped——与手动停止做种同态，
            // 自动续种（bt_auto_reseed）也不会再捞起它。
            let seed_enabled = db
                .get_config("bt_seed_enabled")
                .await?
                .map(|v| v != "0")
                .unwrap_or(true);
            // 新一轮下载完成：清掉上一轮手动恢复做种遗留的限制豁免，新完成的做种照常受限制约束。
            db.set_task_seed_limits_exempt(&task_id, false).await?;
            // 完成阶段（重哈希/搬移可持续数分钟）内用户或队列要求暂停时，
            // 不能再登记为活动做种者：暂停不会被撤销，登记会让 UI 显示
            // 「做种中」而实际不上传。
            let user_paused = cancelled.load(Ordering::SeqCst) || handle.is_paused();
            let start_seeding = async {
                #[cfg(windows)]
                {
                    let seed_handle = handle.clone();
                    let sidecar_path = shared_bt.parts_sidecar_path(&task_id);
                    tokio::task::spawn_blocking(move || {
                        anyhow::ensure!(
                            !has_staging || wrote_sidecar,
                            "completed torrent sidecar unavailable"
                        );
                        let factory =
                            crate::bt_partfile::load_seed_factory(&sidecar_path, &save_path)
                                .map_err(anyhow::Error::msg)?;
                        anyhow::ensure!(
                            !has_staging || factory.is_some(),
                            "completed torrent sidecar missing"
                        );
                        crate::bt_sparse::switch_to_seed_files(&seed_handle, factory)
                    })
                    .await
                    .map_err(|e| DownloadError::Other(format!("{e:#}")))?
                    .map_err(|e| {
                        DownloadError::Other(format!("open completed files for seeding: {e:#}"))
                    })?;
                }
                Ok::<_, DownloadError>(if !seed_enabled || user_paused {
                    shared_bt.pause_task(&task_id).await?;
                    let stopped = crate::bt_seeding::SeedingStopReason::UserStopped;
                    db.update_task_seeding_status(&task_id, stopped.as_i32(), stopped.message())
                        .await?;
                    log_info!(
                        "[BT] task={} seeding not started (disabled by config or task paused/cancelled during completion) — torrent paused",
                        short_id(&task_id)
                    );
                    (stopped.as_i32(), stopped.message())
                } else {
                    // Register the completed torrent as a seeder.  The torrent
                    // stays live so it can upload to peers.  When the
                    // active-seeder cap is reached the torrent is queued and
                    // paused instead; a later reconcile activates it in FIFO
                    // order.
                    let registration = shared_bt
                        .register_seeder(
                            &task_id,
                            handle.clone(),
                            uploaded_at_completion,
                            completed_uploaded_bytes,
                            seed_time_base,
                        )
                        .await;
                    match registration {
                        SeedingRegistration::Activated | SeedingRegistration::AlreadyPresent => {
                            db.set_task_seeding_active(&task_id, chrono::Local::now().timestamp())
                                .await?;
                            (crate::model::SEEDING_STATUS_ACTIVE, "")
                        }
                        SeedingRegistration::Queued => {
                            shared_bt.pause_task(&task_id).await?;
                            if shared_bt.seeding_manager().is_seeding(&task_id).await {
                                // 与 actor 侧 reconcile 的升级竞争：注册后、暂停前它
                                // 可能已被提升为活跃做种者。以 SeedingManager 内存态
                                // 为准，重新解除暂停并落活跃状态，避免三方失配。
                                if shared_bt.resume_task(&task_id).await?.is_none() {
                                    return Err(DownloadError::Other(
                                        "BT seeding resume lost its handle".into(),
                                    ));
                                }
                                db.set_task_seeding_active(
                                    &task_id,
                                    chrono::Local::now().timestamp(),
                                )
                                .await?;
                                (crate::model::SEEDING_STATUS_ACTIVE, "")
                            } else {
                                db.set_task_seeding_queued(&task_id).await?;
                                (
                                    crate::model::SEEDING_STATUS_QUEUED,
                                    crate::model::SEEDING_QUEUED_MESSAGE,
                                )
                            }
                        }
                    }
                })
            };
            let start_error;
            let (seeding_status, seeding_message) = match start_seeding.await {
                Ok(state) => state,
                Err(error) => {
                    start_error = format!("could not start seeding: {error:#}");
                    log_info!("[BT] task={} {start_error}", short_id(&task_id));
                    if shared_bt.unregister_seeder(&task_id).await.is_some() {
                        tracing::debug!(task_id, "rolled back seeding registration");
                    }
                    if let Err(error) = shared_bt.evict(&task_id, false).await {
                        log_info!(
                            "[BT] task={} evict after seeding failure: {error:#}",
                            short_id(&task_id)
                        );
                        // 种子还留在会话里：至少停下上传，与将要写入的「已停止」一致。
                        if let Err(error) = shared_bt.pause_task(&task_id).await {
                            crate::logger::report_warning("BT", "stop unseeded torrent", &error);
                        }
                    }
                    let stopped = crate::bt_seeding::SeedingStopReason::UserStopped.as_i32();
                    db.update_task_seeding_status(&task_id, stopped, &start_error)
                        .await?;
                    (stopped, start_error.as_str())
                }
            };
            let frame = Box::new(ProgressUpdate {
                task_id: task_id.clone(),
                downloaded_bytes: final_total,
                total_bytes: final_total,
                status: STATUS_COMPLETED,
                file_name: completed_name,
                segment_details: Some(finished_segs),
                runtime: Some(bt_runtime(
                    &task_id,
                    final_total,
                    stats.live.as_ref().map(|l| l.snapshot.peer_stats.live),
                )),
                uploaded_bytes: completed_uploaded_bytes,
                seeding_status,
                seeding_message: seeding_message.to_string(),
                seeding_time_secs: seed_time_base,
                ..Default::default()
            });
            // 落库前都不放开。成品租约随落库释放，暂存目录与收尾标记留到清理结束。
            let (stage_leases, output_leases): (Vec<_>, Vec<_>) = completion_paths
                .into_iter()
                .partition(|path| **path == *stage_dir);
            let after_commit = AfterCommit::new(output_leases, async move {
                let _held = (finishing, stage_leases);
                clean_completed_staging(&db, &task_id, &stage_dir).await;
            });
            return Ok(BtInnerExit::Finished(Completion {
                frame,
                after_commit: Some(after_commit),
            }));
        }

        // Progress reporting — runs on every poll cycle (500ms).
        // The elapsed check is kept as a safety guard against sleep jitter.
        if last_report.elapsed() >= Duration::from_millis(450) {
            // Speed: librqbit Speed.mbps is actually MiB/s
            let speed_bps = stats
                .live
                .as_ref()
                .map(|l| (l.download_speed.mbps * 1024.0 * 1024.0) as i64)
                .unwrap_or(0);

            let (peers_live, peers_connecting, peers_queued, peers_seen, peers_dead) = stats
                .live
                .as_ref()
                .map(|l| {
                    let ps = &l.snapshot.peer_stats;
                    (ps.live, ps.connecting, ps.queued, ps.seen, ps.dead)
                })
                .unwrap_or((0, 0, 0, 0, 0));

            let downloaded_pieces = stats
                .live
                .as_ref()
                .map(|l| l.snapshot.downloaded_and_checked_pieces)
                .unwrap_or(0);

            let upload_speed_bps = stats
                .live
                .as_ref()
                .map(|l| (l.upload_speed.mbps * 1024.0 * 1024.0) as i64)
                .unwrap_or(0);

            // If the torrent has entered Paused state while we are still in
            // the progress loop, it means pause_task() already called
            // session.pause() and the handle is now frozen.  The loop is
            // about to exit on the next cancelled-flag check (the watcher
            // task fires asynchronously), but we must not send STATUS_ERROR
            // or STATUS_PREPARING for a genuinely paused torrent.
            // Exit early and let the manager's explicit status=2 signal
            // (sent in pause_task) be the last word on the UI state.
            if is_paused_state {
                log_info!(
                    "[BT] task={} stats.state=Paused while in progress loop — exiting early (pause in progress)",
                    short_id(&task_id)
                );
                return Err(DownloadError::Cancelled);
            }

            let status_code = match stats.state {
                librqbit::TorrentStatsState::Live => STATUS_DOWNLOADING,
                librqbit::TorrentStatsState::Initializing { .. } => STATUS_PREPARING,
                librqbit::TorrentStatsState::Paused => STATUS_PREPARING, // unreachable after guard above
                librqbit::TorrentStatsState::Error => STATUS_ERROR,
            };

            let should_log = status_code != last_logged_status
                || last_progress_log.is_none_or(|t| t.elapsed() >= PROGRESS_LOG_INTERVAL);
            if should_log {
                log_info!(
                    "[BT] task={} state={:?} progress={}/{} (checked={}, fetched={}) pieces={}/{} down={} B/s up={} B/s peers(live={} connecting={} queued={} seen={} dead={})",
                    short_id(&task_id),
                    stats.state,
                    progress,
                    total,
                    checked_progress,
                    fetched,
                    downloaded_pieces,
                    total_pieces,
                    speed_bps,
                    upload_speed_bps,
                    peers_live,
                    peers_connecting,
                    peers_queued,
                    peers_seen,
                    peers_dead
                );
                if tracing::enabled!(tracing::Level::INFO) {
                    let mut working = 0;
                    let mut peers_reported = None;
                    for tracker in handle.trackers() {
                        if matches!(tracker.state, librqbit::TrackerState::Working) {
                            working += 1;
                            if let Some(peers) = tracker.peers_received {
                                peers_reported =
                                    Some(peers_reported.unwrap_or(0_u64) + u64::from(peers));
                            }
                        }
                    }
                    let dht_nodes = session.get_dht().map(|dht| {
                        let stats = dht.stats();
                        (stats.routing_table_size, stats.routing_table_size_v6)
                    });
                    let connections = session.stats_snapshot().connections;
                    let counters = [
                        connections.tcp.v4,
                        connections.tcp.v6,
                        connections.utp.v4,
                        connections.utp.v6,
                        connections.socks.v4,
                        connections.socks.v6,
                        connections.http_proxy.v4,
                        connections.http_proxy.v6,
                        connections.i2p,
                    ]
                    .into_iter()
                    .fold((0_u64, 0_u64), |(success, failure), count| {
                        (
                            success.saturating_add(count.successes),
                            failure.saturating_add(count.errors),
                        )
                    });
                    let session_transport_window = previous_connections.replace(counters).map(
                        |(success, failure): (u64, u64)| {
                            (
                                counters.0.saturating_sub(success),
                                counters.1.saturating_sub(failure),
                            )
                        },
                    );
                    let session_transport_fail_rate =
                        session_transport_window.and_then(|(success, failure)| {
                            let completed = success.saturating_add(failure);
                            (completed > 0).then_some(failure as f64 / completed as f64)
                        });
                    tracing::info!(
                        task_id = short_id(&task_id),
                        working_trackers = working,
                        ?dht_nodes,
                        ?pex_allowed,
                        ?session_transport_window,
                        ?session_transport_fail_rate,
                        latest_peer_sum = ?peers_reported,
                        "BT tracker discovery summary"
                    );
                }
                last_progress_log = Some(Instant::now());
                last_logged_status = status_code;
            }

            let seg_details = build_bt_segments(
                total,
                progress,
                &stats.file_progress,
                &file_offsets,
                total_pieces,
                downloaded_pieces,
            );

            // Persist cumulative upload for seeding ratio accounting.
            let cumulative_upload = stats
                .live
                .as_ref()
                .map(|l| l.snapshot.uploaded_bytes as i64)
                .unwrap_or(0);

            if progress_tx
                .send(ProgressUpdate {
                    task_id: task_id.clone(),
                    downloaded_bytes: progress,
                    total_bytes: total,
                    status: status_code,
                    error_message: String::new(),
                    file_name: String::new(),
                    segment_details: Some(seg_details),
                    runtime: Some(bt_runtime(
                        &task_id,
                        total,
                        stats.live.as_ref().map(|l| l.snapshot.peer_stats.live),
                    )),
                    uploaded_bytes: cumulative_upload,
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("BT progress receiver closed during shutdown");
                return Err(DownloadError::Cancelled);
            }

            last_report = Instant::now();
        }

        // Periodic DB save (every 3s).
        // Use checked_progress for DB persistence (not fetched_bytes) to
        // avoid inflating progress with partial pieces that would need
        // re-download after restart.
        if checked_progress > 0 && last_db_save.elapsed() >= Duration::from_secs(3) {
            db.update_task_progress(&task_id, checked_progress).await?;
            if total > 0 {
                db.update_task_total_bytes(&task_id, total).await?;
            }
            // 上传量不在此落库：progress_reporter 对 ProgressUpdate.uploaded_bytes
            // 做增量累计（add_task_uploaded_bytes），绝对值覆盖写会在 librqbit
            // 计数器因暂停/恢复归零后清掉已累计值。
            last_db_save = Instant::now();
        }

        // Poll interval — aligned with the progress reporting interval (500ms)
        // to avoid wasted cycles.  Cancel detection latency of 500ms is
        // acceptable since the manager layer handles session.pause() directly.
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
