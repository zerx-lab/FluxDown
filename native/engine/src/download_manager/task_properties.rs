//! Unified task edit coordinator. Writer shutdown and file copies never block actor dispatch.
use super::{DownloadManager, is_safe_file_name};
use crate::{
    task_edit::{self, EditTask, PreparedEdit, storage::MovePlan},
    task_jobs::TaskJobGuard,
};
use std::{path::PathBuf, pin::Pin};

/// A pending edit owns its task until the save commits or fails.
pub struct TaskEditSession {
    edit: PreparedEdit,
    guard: TaskJobGuard,
    resume_after: bool,
    #[cfg(feature = "bt")]
    reseed: bool,
}

/// Work which the host must await outside the download actor.
pub type TaskEditJob = Pin<Box<dyn Future<Output = TaskEditOutcome> + Send>>;

/// Next step in one task save.
#[allow(
    clippy::large_enum_variant,
    reason = "The host already boxes pending work; keep inline sessions to avoid a second allocation for writer shutdown."
)]
pub enum TaskEditStep {
    /// Wait for the existing writer's normal completion notification, then continue.
    Waiting(TaskEditSession),
    /// Copy/publish the files outside the actor, then call `finish_task_edit`.
    Started(TaskEditJob),
    /// Settings were committed without moving files.
    Applied,
}

/// Relocation outcome; metadata has not yet changed.
pub struct TaskEditOutcome {
    session: TaskEditSession,
    plan: MovePlan,
    result: Result<(), String>,
}

/// A completed or rejected relocation awaiting actor-side scheduling and notification.
pub struct SettledTaskEdit {
    session: TaskEditSession,
    result: Result<(), String>,
    recovery_pending: bool,
}

impl DownloadManager {
    /// Validate a complete save before cancelling a writer or touching files.
    pub async fn begin_task_edit(&mut self, patch: EditTask) -> Result<TaskEditStep, String> {
        let id = patch.task_id.clone();
        if self.edit_jobs.is_running(&id) || self.bt_move_running(&id) {
            return Err("edit-busy".into());
        }
        let edit = task_edit::prepare(&self.db, patch).await?;
        if (edit.original.record_flv && edit.original.status != 3)
            || self
                .db
                .recording_journal(&id)
                .await
                .map_err(|e| e.to_string())?
                .is_some()
        {
            return Err("edit-busy".into());
        }
        #[cfg(feature = "bt")]
        if edit.relocate && super::is_bt_url(&edit.original.url) && self.bt_move_pending(&id).await
        {
            return Err("edit-busy".into());
        }
        if edit.original.file_name != edit.updated.file_name
            || edit.original.save_dir != edit.updated.save_dir
        {
            self.check_file_clear_path_edit(&edit.original)?;
            super::recover_offline_audio(&self.db, &id)
                .await
                .map_err(|e| e.to_string())?;
        }
        #[cfg(feature = "bt")]
        if edit.relocate
            && super::is_bt_url(&edit.original.url)
            && (self.integrity_checks.is_running(&id)
                || self.file_hash_jobs.is_running(&id)
                || self
                    .bt_session
                    .as_ref()
                    .is_some_and(|bt| bt.is_finishing(&id) || bt.is_reseeding(&id)))
        {
            return Err("edit-busy".into());
        }
        if edit.relocate {
            if self
                .db
                .get_config(&MovePlan::journal_key(&id))
                .await
                .map_err(|error| format!("db: {error:#}"))?
                .is_some()
            {
                return Err("edit-busy".into());
            }
            // A pending discard can leave a registered partial already unlinked.
            // Wait for the writer to stop before reconciling it at the old path.
            let discard_pending = !edit.original.checksum.is_empty()
                && self
                    .db
                    .http_checksum_discard(&id)
                    .await
                    .map_err(|error| format!("move: {error}"))?
                    .is_some();
            if !discard_pending {
                self.edit_move_plan(&edit, false).await?;
            }
        }
        let active = self.active_tasks.contains_key(&id) || matches!(edit.original.status, 1 | 5);
        let future = edit.updated.properties.scheduled_at > crate::auth::now_unix();
        let stop = active && (edit.reconnect || edit.relocate || future);
        let resume_after = stop || (edit.original.status == 4 && edit.reconnect);
        if stop {
            self.pause_task_for_reconnect(&id).await;
            if let Some(pending) = self.pending_pauses.get_mut(&id) {
                pending.resume_requested = false;
            }
        }
        let guard = self.edit_jobs.begin(&id).ok_or("edit-busy")?;
        let session = TaskEditSession {
            edit,
            guard,
            resume_after,
            #[cfg(feature = "bt")]
            reseed: false,
        };
        self.continue_task_edit(session).await
    }

    /// Continue only after the previous writer has stopped flushing its files.
    pub async fn continue_task_edit(
        &mut self,
        session: TaskEditSession,
    ) -> Result<TaskEditStep, String> {
        #[cfg(feature = "bt")]
        let mut session = session;
        let id = session.edit.original.task_id.clone();
        if session.guard.token().is_cancelled() {
            self.abandon_task_edit(session).await;
            return Err("edit-cancelled".into());
        }
        if self.pending_pauses.contains_key(&id) {
            return Ok(TaskEditStep::Waiting(session));
        }
        let current = match self.db.load_task_by_id(&id).await {
            Ok(Some(task)) => task,
            Ok(None) => {
                self.abandon_task_edit(session).await;
                return Err("not-found".into());
            }
            Err(error) => {
                self.abandon_task_edit(session).await;
                return Err(format!("db: {error:#}"));
            }
        };
        // A probe may have finalized the name while cancellation was in flight. Never move the wrong file.
        if current.file_name != session.edit.original.file_name
            || current.save_dir != session.edit.original.save_dir
            || (current.status == 3 && session.edit.original.status != 3)
        {
            self.abandon_task_edit(session).await;
            return Err("edit-conflict".into());
        }
        if session.edit.relocate {
            #[cfg(feature = "bt")]
            if super::is_bt_url(&session.edit.original.url)
                && let Err(error) = self.detach_bt_for_task_edit(&mut session).await
            {
                self.abandon_task_edit(session).await;
                return Err(error);
            }
            if !current.checksum.is_empty() {
                match crate::downloader::recover_http_checksum_discard(
                    &self.db,
                    &id,
                    &current.save_dir,
                    &current.file_name,
                )
                .await
                {
                    Ok(true) => {
                        self.checksum_preludes.remove(&id);
                    }
                    Ok(false) => {}
                    Err(error) => {
                        self.abandon_task_edit(session).await;
                        return Err(format!("move: {error}"));
                    }
                }
            }
            match self.edit_move_plan(&session.edit, true).await {
                Ok(mut plan) => {
                    let db = self.db.clone();
                    Ok(TaskEditStep::Started(Box::pin(async move {
                        let result = async {
                            plan.publish(&db, &session.guard.token()).await?;
                            #[cfg(feature = "bt")]
                            plan.flat
                                .prepare_replacement(
                                    &db,
                                    &plan.task_id,
                                    &plan.old_dir,
                                    &plan.new_dir,
                                )
                                .await?;
                            Ok(())
                        }
                        .await;
                        TaskEditOutcome {
                            session,
                            plan,
                            result,
                        }
                    })))
                }
                Err(error) => {
                    self.abandon_task_edit(session).await;
                    Err(error)
                }
            }
        } else {
            let result = self
                .db
                .commit_task_edit(&session.edit, None)
                .await
                .map_err(|error| format!("db: {error:#}"));
            self.complete_task_edit(SettledTaskEdit {
                session,
                result,
                recovery_pending: false,
            })
            .await?;
            Ok(TaskEditStep::Applied)
        }
    }

    /// Roll back published targets on failure; old files remain intact throughout.
    pub async fn finish_task_edit(&mut self, outcome: TaskEditOutcome) -> Result<(), String> {
        let cleanup = self.commit_task_relocation(outcome).await?;
        self.complete_task_edit(cleanup.await).await
    }

    /// Commit the task and its journal in the actor, then run the returned cleanup off-actor.
    pub async fn commit_task_relocation(
        &mut self,
        outcome: TaskEditOutcome,
    ) -> Result<impl Future<Output = SettledTaskEdit> + Send + 'static + use<>, String> {
        let TaskEditOutcome {
            session,
            mut plan,
            mut result,
        } = outcome;
        if session.guard.token().is_cancelled() {
            result = Err("edit-cancelled".into());
        }
        if result.is_ok()
            && let Err(error) = self
                .db
                .commit_task_edit(&session.edit, Some(&mut plan))
                .await
        {
            if matches!(&error, task_edit::TaskEditCommitError::Unconfirmed(_)) {
                // Recovery needs both copies until it can read the committed location.
                return Err(format!("db: {error:#}; task edit commit unconfirmed"));
            }
            result = Err(format!("db: {error:#}"));
        }
        let db = self.db.clone();
        Ok(async move {
            let recovery_pending = if let Err(error) = &mut result {
                match plan.rollback(&db).await {
                    Ok(()) => false,
                    Err(rollback) => {
                        crate::log_warn!(
                            "[task-edit] rollback failed (journal retained): {rollback}"
                        );
                        error.push_str(&format!("; {rollback}"));
                        true
                    }
                }
            } else {
                match plan.clean_sources(&db).await {
                    Ok(()) => false,
                    Err(error) => {
                        crate::log_warn!(
                            "[task-edit] source cleanup failed (journal retained): {error}"
                        );
                        true
                    }
                }
            };
            SettledTaskEdit {
                session,
                result,
                recovery_pending,
            }
        })
    }

    /// Cancel an unfinished save, restoring only the state interrupted by this save.
    pub async fn abandon_task_edit(&mut self, session: TaskEditSession) {
        let id = session.edit.original.task_id.clone();
        let cancelled = session.guard.token().is_cancelled();
        let resume = session.resume_after && !session.guard.token().is_cancelled();
        #[cfg(feature = "bt")]
        let reseed = session.reseed && !session.guard.token().is_cancelled();
        drop(session);
        if cancelled {
            self.pause_task(&id).await;
            return;
        }
        #[cfg(feature = "bt")]
        if reseed {
            self.restore_after_move(&id, true, false).await;
        }
        if resume {
            self.resume_task(&id).await;
        }
    }

    /// Release the edit guard and apply the result once storage work has finished.
    pub async fn complete_task_edit(&mut self, settled: SettledTaskEdit) -> Result<(), String> {
        let SettledTaskEdit {
            session,
            result,
            recovery_pending,
        } = settled;
        if let Err(error) = result {
            if recovery_pending {
                drop(session);
                self.send_tasks_snapshot().await;
            } else {
                self.abandon_task_edit(session).await;
            }
            return Err(error);
        }
        let TaskEditSession {
            edit,
            guard,
            resume_after,
            #[cfg(feature = "bt")]
            reseed,
        } = session;
        let id = edit.updated.task_id.clone();
        let cancelled = guard.token().is_cancelled();
        if let Some(limiter) = self.task_limiters.get(&id) {
            limiter.set_task_override(edit.updated.properties.download_limit_bps as u64);
        }
        #[cfg(feature = "bt")]
        if super::is_bt_url(&edit.updated.url) {
            self.apply_task_bt_limits(&edit.updated).await;
        }
        if let Some(queued) = self
            .pending_queue
            .items
            .iter_mut()
            .find(|q| q.task_id == id)
        {
            queued.file_name.clone_from(&edit.updated.file_name);
            queued.save_dir.clone_from(&edit.updated.save_dir);
            queued.proxy_url.clone_from(&edit.updated.proxy_url);
            queued.segments = edit.updated.segments;
            queued.is_resume = true;
        }
        let scheduled = edit.updated.properties.scheduled_at;
        if scheduled > 0 {
            self.scheduled_tasks.insert(id.clone(), scheduled);
        } else {
            self.scheduled_tasks.remove(&id);
        }
        self.auto_failover_pending.remove(&id);
        self.auto_failover_attempts.remove(&id);
        drop(guard);
        if cancelled || scheduled > crate::auth::now_unix() {
            self.pause_task_silent(&id).await;
        } else if resume_after && !recovery_pending {
            self.resume_task(&id).await;
        }
        #[cfg(feature = "bt")]
        if reseed && !cancelled && !recovery_pending {
            self.restore_after_move(&id, true, false).await;
        }
        self.send_tasks_snapshot().await;
        Ok(())
    }

    async fn edit_move_plan(
        &self,
        edit: &PreparedEdit,
        _settled: bool,
    ) -> Result<MovePlan, String> {
        let old = &edit.original;
        let new = &edit.updated;
        if old.status == 3 && self.has_unowned_existing_path(&old.task_id).await {
            return Err("shared-source-file".into());
        }
        if !old.file_name.is_empty() && !is_safe_file_name(&old.file_name) {
            return Err("invalid-original-name".into());
        }
        let old_dir = PathBuf::from(&old.save_dir);
        let new_dir = PathBuf::from(&new.save_dir);
        let old_path = old_dir.join(&old.file_name);
        let new_path = new_dir.join(&new.file_name);
        let is_bt = super::is_bt_url(&old.url);
        let owned = if is_bt {
            None
        } else {
            Some(
                self.db
                    .load_cleanup_task(&old.task_id)
                    .await
                    .map_err(|e| format!("db: {e:#}"))?
                    .ok_or("not-found")?,
            )
        };
        // Check both at preflight and after writer shutdown: a live probe can
        // commit its first watermark while cancellation is in flight. A copy
        // would invalidate the recording's file identity on either track.
        if old.status != 3
            && let Some(task) = &owned
            && super::RecordingPartial::blocks_move(task)
        {
            return Err("edit-busy".into());
        }
        // A registered audio track starts after the primary video was published.
        // Its segment progress never establishes ownership of a video partial.
        let require_primary = old.status == 3
            || owned.as_ref().is_some_and(|task| {
                !task.audio_partial_name.is_empty() || !task.audio_output_name.is_empty()
            });
        // A direct pair may pause after recording its raw video but before
        // registering an audio partial. The file version proves ownership.
        let require_primary = require_primary
            || (owned.as_ref().is_some_and(|task| task.has_checkpoint)
                && !old.file_name.is_empty()
                && self
                    .db
                    .dash_pair_video_checkpoint(&old.task_id)
                    .await
                    .map_err(|error| format!("move: {error}"))?
                    .validated(&old_path)
                    .await
                    .map_err(|error| format!("move: {error}"))?
                    .is_some());
        let mut candidates = Vec::new();
        if require_primary {
            if old.file_name.is_empty() {
                return Err("missing-source-file".into());
            }
            candidates.push((old_path, new_path.clone()));
        }
        #[cfg(feature = "bt")]
        let mut flat_names = std::collections::HashSet::new();
        #[cfg(feature = "bt")]
        if is_bt {
            let (names, track_flat) = self
                .bt_move_names(old, _settled)
                .await
                .map_err(|e| format!("move: {e:#}"))?;
            let stage = format!("{}{}", crate::bt_downloader::BT_STAGE_PREFIX, old.task_id);
            for name in names {
                // The staging directory is not a published flat file.
                if track_flat && name != stage {
                    flat_names.insert(name.clone());
                }
                if !require_primary || name != old.file_name {
                    // bt_move_names already observed this entry on disk.
                    candidates.push((old_dir.join(&name), new_dir.join(name)));
                }
            }
        }
        if let Some(owned) = &owned
            && !require_primary
            && !old.file_name.is_empty()
        {
            let partial = &owned.http_partial_name;
            if !partial.is_empty() && !is_safe_file_name(partial) {
                return Err("invalid-artifact-name".into());
            }
            if !partial.is_empty() || super::owns_main_partial(owned, None) {
                let source = if partial.is_empty() {
                    super::download_temp_path(&old.save_dir, &old.file_name)
                } else {
                    old_dir.join(partial)
                };
                let target = if partial.is_empty() || old.file_name != new.file_name {
                    super::download_temp_path(&new.save_dir, &new.file_name)
                } else {
                    new_dir.join(partial)
                };
                candidates.push((source, target));
            }
        }
        // Registrations are relative to save_dir. Skipping a missing source would
        // transfer ownership to an unrelated file in the destination directory.
        let mut register = |(source, target)| {
            if !candidates.iter().any(|(path, _)| *path == source) {
                candidates.push((source, target));
            }
        };
        if !is_bt {
            for pair in self
                .registered_audio_moves(old, &new_dir, &new.file_name)
                .await?
                .into_iter()
                .flatten()
            {
                register(pair);
            }
        }
        for name in self
            .db
            .load_task_artifacts(&old.task_id)
            .await
            .map_err(|e| format!("db: {e:#}"))?
        {
            if !is_safe_file_name(&name) {
                return Err("invalid-artifact-name".into());
            }
            register((old_dir.join(&name), new_dir.join(&name)));
        }
        let mut pairs = Vec::new();
        let resolved_target = resolve_directory(&new_dir).await?;
        if super::file_name_claimed_by_others(
            &self.db,
            &new.save_dir,
            &new.file_name,
            std::slice::from_ref(&new.task_id),
        )
        .await
        {
            return Err("target-exists".into());
        }
        for (source, target) in candidates {
            if source == target {
                continue;
            }
            match tokio::fs::symlink_metadata(&source).await {
                Ok(meta) if !(meta.is_file() || is_bt && meta.is_dir()) => {
                    return Err("unsupported-task-file-type".into());
                }
                Ok(meta) => {
                    let name =
                        crate::output::file_name(&source).map_err(|_| "invalid-original-name")?;
                    let excluded = std::slice::from_ref(&old.task_id);
                    if super::file_name_claimed_by_others(&self.db, &old.save_dir, name, excluded)
                        .await
                    {
                        return Err("shared-source-file".into());
                    }
                    if meta.is_dir() {
                        let canonical = tokio::fs::canonicalize(&source)
                            .await
                            .map_err(task_edit::storage::source_error)?;
                        if resolved_target.starts_with(canonical) {
                            return Err("destination-inside-source".into());
                        }
                    }
                    if target != new_path
                        && super::file_name_claimed_by_others(
                            &self.db,
                            &new.save_dir,
                            crate::output::file_name(&target).map_err(|_| "invalid-name")?,
                            excluded,
                        )
                        .await
                    {
                        return Err("target-exists".into());
                    }
                    if tokio::fs::try_exists(&target)
                        .await
                        .map_err(|e| format!("move: {e}"))?
                    {
                        return Err("target-exists".into());
                    }
                    pairs.push((source, target));
                }
                Err(e) => return Err(task_edit::storage::source_error(e)),
            }
        }
        Ok(MovePlan::new(
            old,
            new,
            pairs,
            #[cfg(feature = "bt")]
            task_edit::storage::FlatEditCopies::new(flat_names),
        ))
    }

    /// Reuse the host's existing scheduler tick, with no filesystem reads while unscheduled.
    pub async fn tick_task_schedules(&mut self) {
        let now = crate::auth::now_unix();
        let due: Vec<_> = self
            .scheduled_tasks
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            if self.edit_jobs.is_running(&id) {
                continue;
            }
            let task = match self.db.load_task_by_id(&id).await {
                Ok(Some(task)) => task,
                Ok(None) => {
                    self.scheduled_tasks.remove(&id);
                    continue;
                }
                Err(error) => {
                    crate::logger::report_error("task-edit", "load scheduled task", &error);
                    continue;
                }
            };
            if self
                .queues
                .get(&task.queue_id)
                .is_some_and(|q| !q.is_running)
            {
                continue;
            }
            match self.db.get_config(&MovePlan::journal_key(&id)).await {
                Ok(None) => {}
                Ok(Some(_)) => continue,
                Err(error) => {
                    crate::logger::report_error(
                        "task-edit",
                        "check scheduled task relocation",
                        &error,
                    );
                    continue;
                }
            }
            if let Err(error) = self.clear_task_schedule(&id).await {
                crate::logger::report_error("task-edit", "consume one-shot schedule", &error);
                continue;
            }
            self.resume_task(&id).await;
        }
    }

    pub(super) async fn clear_task_schedule(
        &mut self,
        task_id: &str,
    ) -> Result<(), crate::db::DbError> {
        if self.scheduled_tasks.contains_key(task_id) {
            let mut task = self
                .db
                .load_task_by_id(task_id)
                .await?
                .ok_or(sqlx::Error::RowNotFound)?;
            task.properties.scheduled_at = 0;
            let raw = serde_json::to_string(&task.properties).map_err(|_| {
                crate::db::DbError::InvalidConfig("schedule encoding failed".into())
            })?;
            sqlx::query("UPDATE tasks SET edit_properties = $1 WHERE id = $2")
                .bind(raw)
                .bind(task_id)
                .execute(self.db.pool())
                .await?;
            self.scheduled_tasks.remove(task_id);
        }
        Ok(())
    }

    pub(super) fn limiter_for_task(
        &mut self,
        task_id: &str,
        queue_id: &str,
        limit: i64,
    ) -> crate::speed_limiter::SpeedLimiter {
        let limiter = self
            .queue_limiter_for(queue_id)
            .with_task_override(limit.max(0) as u64);
        self.task_limiters
            .insert(task_id.to_owned(), limiter.clone());
        limiter
    }
}

#[cfg(feature = "bt")]
impl DownloadManager {
    async fn detach_bt_for_task_edit(
        &mut self,
        session: &mut TaskEditSession,
    ) -> Result<(), String> {
        let task = &session.edit.original;
        if let Some(bt) = self.bt_session.clone() {
            bt.evict(&task.task_id, true)
                .await
                .map_err(|e| format!("move: {e:#}"))?;
            session.reseed = task.status == 3
                && matches!(
                    task.seeding_status,
                    super::SEEDING_STATUS_ACTIVE | super::SEEDING_STATUS_QUEUED
                );
            if let Some(seed) = bt.unregister_seeder(&task.task_id).await {
                self.db
                    .set_task_seeding_time(&task.task_id, seed.seed_time_secs)
                    .await
                    .map_err(|e| format!("db: {e:#}"))?;
            }
        }
        Ok(())
    }
}

async fn resolve_directory(path: &std::path::Path) -> Result<PathBuf, String> {
    let mut ancestor = path;
    let mut suffix = Vec::new();
    loop {
        match tokio::fs::canonicalize(ancestor).await {
            Ok(mut resolved) => {
                if !tokio::fs::metadata(&resolved)
                    .await
                    .map_err(|e| format!("move: {e}"))?
                    .is_dir()
                {
                    return Err("invalid-directory".into());
                }
                for name in suffix.into_iter().rev() {
                    resolved.push(name);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                suffix.push(ancestor.file_name().ok_or("invalid-directory")?.to_owned());
                ancestor = ancestor.parent().ok_or("invalid-directory")?;
            }
            Err(error) => return Err(format!("move: {error}")),
        }
    }
}

#[cfg(all(test, any(unix, feature = "bt")))]
fn test_manager(
    db: crate::db::Db,
    root: &std::path::Path,
    from: &str,
) -> Result<DownloadManager, crate::downloader::DownloadError> {
    DownloadManager::new(
        db,
        super::DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: from.to_owned(),
            app_data_dir: String::new(),
            data_dir: root.to_path_buf(),
            bt_config: crate::bt_config::BtConfig {
                enabled: false,
                ..Default::default()
            },
            proxy_config: Default::default(),
            user_agent: String::new(),
        },
        std::sync::Arc::new(crate::NoopSink),
        std::sync::Arc::new(crate::NoopSelection),
    )
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn unsealed_recording_blocks_relocation() -> Result<(), Box<dyn std::error::Error>> {
    use crate::recording::{Control, fixtures::Directory, store::Track};

    for (url, identity) in [
        ("https://example.test/live.m3u8", "hls:video"),
        ("https://example.test/live.mpd", "dash:video"),
    ] {
        let root = Directory::new()?;
        let from = root.0.to_str().ok_or("non-UTF-8 fixture")?;
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        db.seed_builtin_queues().await?;
        db.insert_task(
            "live",
            url,
            "stream.ts",
            from,
            1,
            0,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            0,
        )
        .await?;
        db.update_task_status("live", 2, "").await?;
        let mut manager = test_manager(db.clone(), &root.0, from)?;
        let target = root.0.join("moved");
        let patch = EditTask {
            task_id: "live".into(),
            expected_revision: task_edit::snapshot(&db, "live").await?.revision,
            save_dir: Some(target.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let pending = task_edit::prepare(&db, patch.clone()).await?;
        let path = root
            .0
            .join(format!("stream.ts{}", crate::downloader::TEMP_EXT));
        let mut track = Track::open(
            &db,
            &Control::new("live"),
            &path,
            "hls_resume_live",
            false,
            identity,
        )
        .await?;
        track.append(1, b"", b"media").await?;
        drop(track);
        assert!(matches!(
            manager.edit_move_plan(&pending, true).await,
            Err(error) if error == "edit-busy"
        ));
        assert!(matches!(
            manager.begin_task_edit(patch).await,
            Err(error) if error == "edit-busy"
        ));
        assert_eq!(
            manager.rename_task("live", "new.ts").await,
            Err("edit-busy".into())
        );
        assert_eq!(std::fs::read(path)?, b"media");
        assert!(!target.try_exists()?);
    }
    Ok(())
}

#[cfg(all(test, feature = "bt"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{
        bt_downloader::FlatFileStamp, bt_durability::sync_dir, db::Db,
        download_manager::BtMoveStart,
    };
    use std::path::Path;

    const TASK_ID: &str = "flat-properties";
    const OWNERSHIP_KEY: &str = "bt_completion_flat_flat-properties";

    async fn publish_flat(
        manager: &DownloadManager,
        patch: EditTask,
        force_copy: bool,
        sync: task_edit::storage::SyncDir,
    ) -> TaskEditOutcome {
        let edit = task_edit::prepare(&manager.db, patch).await.unwrap();
        let mut plan = manager.edit_move_plan(&edit, true).await.unwrap();
        let guard = manager.edit_jobs.begin(&edit.original.task_id).unwrap();
        let result = plan
            .publish_with(&manager.db, &guard.token(), force_copy, sync)
            .await;
        TaskEditOutcome {
            session: TaskEditSession {
                edit,
                guard,
                resume_after: false,
                reseed: false,
            },
            plan,
            result,
        }
    }

    async fn flat_properties_fixture(root: &Path, from: &Path) -> (DownloadManager, String) {
        let source = from.join("extra.bin");
        std::fs::create_dir(from).unwrap();
        std::fs::write(&source, b"torrent").unwrap();
        let original = FlatFileStamp::read(&source).unwrap().unwrap();
        let ownership = serde_json::json!({
            "info_hash": "fixture",
            "names": {},
            "published_files": {"extra.bin": &original},
        })
        .to_string();

        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        let id = TASK_ID;
        let from_path = from.to_str().unwrap();
        db.insert_task(
            id,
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
        db.update_task_status(id, 2, "").await.unwrap();
        db.set_config(OWNERSHIP_KEY, &ownership).await.unwrap();
        let manager = test_manager(db, root, from_path).unwrap();
        (manager, ownership)
    }

    async fn publish_flat_copy(manager: &DownloadManager, patch: EditTask) -> TaskEditOutcome {
        let outcome = publish_flat(manager, patch, true, sync_dir).await;
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        outcome
    }

    async fn save_dir_patch(db: &Db, edited: &Path) -> EditTask {
        EditTask {
            task_id: TASK_ID.to_owned(),
            expected_revision: task_edit::snapshot(db, TASK_ID).await.unwrap().revision,
            save_dir: Some(edited.to_str().unwrap().to_owned()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn flat_properties_changed_copy_never_retires_original() {
        for committed in [false, true] {
            for bytes in [&b"bad"[..], &b"changed"[..]] {
                let root = tempfile::tempdir().unwrap();
                let from = root.path().join("from");
                let edited = root.path().join("edited");
                let (mut manager, _) = flat_properties_fixture(root.path(), &from).await;
                let db = manager.db.clone();
                let mut outcome =
                    publish_flat_copy(&manager, save_dir_patch(&db, &edited).await).await;
                let key = outcome.plan.key();
                if committed {
                    db.commit_task_edit(&outcome.session.edit, Some(&mut outcome.plan))
                        .await
                        .unwrap();
                }
                let target = edited.join("extra.bin");
                let modified = target.metadata().unwrap().modified().unwrap();
                std::fs::write(&target, bytes).unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(&target)
                    .unwrap()
                    .set_modified(modified)
                    .unwrap();
                if committed {
                    drop(outcome);
                    assert!(task_edit::storage::recover(&db).await.is_err());
                    assert!(db.get_config(&key).await.unwrap().is_some());
                } else {
                    assert!(manager.finish_task_edit(outcome).await.is_err());
                    assert_eq!(
                        db.load_task_by_id(TASK_ID).await.unwrap().unwrap().save_dir,
                        from.to_string_lossy()
                    );
                }
                assert_eq!(std::fs::read(from.join("extra.bin")).unwrap(), b"torrent");
            }
        }
    }

    #[tokio::test]
    async fn flat_properties_offline_destination_isolates_startup_and_deletion() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let edited = root.path().join("edited");
        let (mut manager, _) = flat_properties_fixture(root.path(), &from).await;
        let db = manager.db.clone();
        let mut outcome = publish_flat_copy(&manager, save_dir_patch(&db, &edited).await).await;
        let key = outcome.plan.key();
        db.commit_task_edit(&outcome.session.edit, Some(&mut outcome.plan))
            .await
            .unwrap();
        drop(outcome);
        std::fs::rename(&edited, root.path().join("offline")).unwrap();
        db.insert_task(
            "other",
            "https://example.org/other",
            "other",
            from.to_str().unwrap(),
            1,
            1,
            "",
            "",
            "",
            2,
        )
        .await
        .unwrap();
        manager.load_and_send_all_tasks().await;
        assert!(manager.startup_reset_done);
        assert!(manager.delete_task(TASK_ID, false).await.is_err());
        let result = manager
            .delete_tasks_batch(&[TASK_ID.to_owned(), "other".to_owned()], true)
            .await
            .unwrap();
        assert_eq!((result.deleted, result.failed), (1, 1));
        assert!(db.load_task_by_id("other").await.unwrap().is_none());
        assert!(db.get_config(&key).await.unwrap().is_some());
        assert_eq!(std::fs::read(from.join("extra.bin")).unwrap(), b"torrent");
    }

    #[tokio::test]
    async fn flat_properties_copy_preserves_ownership_for_move_storage() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let edited = root.path().join("edited");
        let moved = root.path().join("moved");
        let source = from.join("extra.bin");
        let target = edited.join("extra.bin");
        let (mut manager, ownership) = flat_properties_fixture(root.path(), &from).await;
        std::fs::create_dir(&edited).unwrap();
        std::fs::create_dir(&moved).unwrap();
        let original = FlatFileStamp::read(&source).unwrap().unwrap();
        let db = manager.db.clone();
        let id = TASK_ID;
        let key = OWNERSHIP_KEY;
        let from_path = from.to_str().unwrap();
        let patch = save_dir_patch(&db, &edited).await;

        let interrupted = publish_flat_copy(&manager, patch.clone()).await;
        assert!(!original.same_owner(&FlatFileStamp::read(&target).unwrap().unwrap()));
        drop(interrupted);
        task_edit::storage::recover(&db).await.unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), b"torrent");
        assert!(!target.exists());
        assert_eq!(
            db.get_config(key).await.unwrap().as_deref(),
            Some(ownership.as_str())
        );

        let replaced = publish_flat_copy(&manager, patch.clone()).await;
        std::fs::rename(&target, edited.join("displaced")).unwrap();
        std::fs::write(&target, b"foreign").unwrap();
        assert!(
            manager
                .finish_task_edit(replaced)
                .await
                .unwrap_err()
                .contains("target changed")
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"foreign");
        assert_eq!(std::fs::read(&source).unwrap(), b"torrent");
        std::fs::remove_file(&target).unwrap();

        sqlx::query(
            "CREATE TRIGGER reject_flat_edit BEFORE UPDATE OF value ON config \
             WHEN NEW.key = 'bt_completion_flat_flat-properties' \
             BEGIN SELECT RAISE(ABORT, 'injected flat journal failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let failed = publish_flat_copy(&manager, patch.clone()).await;
        assert!(
            manager
                .finish_task_edit(failed)
                .await
                .unwrap_err()
                .contains("injected flat journal failure")
        );
        assert_eq!(
            db.load_task_by_id(id).await.unwrap().unwrap().save_dir,
            from_path
        );
        assert_eq!(
            db.get_config(key).await.unwrap().as_deref(),
            Some(ownership.as_str())
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"torrent");
        assert!(!target.exists());
        sqlx::query("DROP TRIGGER reject_flat_edit")
            .execute(db.pool())
            .await
            .unwrap();

        sqlx::query(
            "CREATE TRIGGER reject_flat_cleanup_arm BEFORE UPDATE OF value ON config \
             WHEN NEW.key = 'task_edit_move_flat-properties' \
             AND json_extract(NEW.value, '$.flat.cleanup_armed') = 1 \
             BEGIN SELECT RAISE(ABORT, 'injected cleanup arm failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let failed = publish_flat_copy(&manager, patch.clone()).await;
        assert!(
            manager
                .finish_task_edit(failed)
                .await
                .unwrap_err()
                .contains("injected cleanup arm failure")
        );
        assert_eq!(
            db.load_task_by_id(id).await.unwrap().unwrap().save_dir,
            from_path
        );
        assert_eq!(
            db.get_config(key).await.unwrap().as_deref(),
            Some(ownership.as_str())
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"torrent");
        assert!(!target.exists());
        sqlx::query("DROP TRIGGER reject_flat_cleanup_arm")
            .execute(db.pool())
            .await
            .unwrap();

        let mut successful = publish_flat_copy(&manager, patch).await;
        let plan = &mut successful.plan;
        plan.flat
            .prepare_replacement(&db, id, &plan.old_dir, &plan.new_dir)
            .await
            .unwrap();
        let cleanup = manager.commit_task_relocation(successful).await.unwrap();
        assert!(source.exists());
        assert!(manager.edit_jobs.is_running(id));
        db.insert_task(
            "unrelated",
            "https://example.org/other",
            "other",
            from_path,
            1,
            1,
            "",
            "",
            "",
            2,
        )
        .await
        .unwrap();
        manager
            .set_task_proxy("unrelated", "http://localhost:8080")
            .await
            .unwrap();
        assert_eq!(
            db.load_task_by_id("unrelated")
                .await
                .unwrap()
                .unwrap()
                .proxy_url,
            "http://localhost:8080"
        );
        manager.complete_task_edit(cleanup.await).await.unwrap();
        assert!(!manager.edit_jobs.is_running(id));
        assert!(!source.exists());
        assert_eq!(std::fs::read(&target).unwrap(), b"torrent");
        let BtMoveStart::Started(job) = manager
            .begin_bt_move(id, moved.to_str().unwrap(), false)
            .await
            .unwrap()
        else {
            panic!("paused torrent should start a storage move");
        };
        manager.finish_bt_move(job.await).await.unwrap();
        assert!(!target.exists());
        assert_eq!(std::fs::read(moved.join("extra.bin")).unwrap(), b"torrent");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn flat_properties_destination_ancestor_sync_failure_prevents_metadata_commit() {
        fn reject_new_parent(dir: &Path) -> std::io::Result<()> {
            if dir.ends_with("new-parent") {
                return Err(std::io::Error::other(
                    "injected destination ancestor sync failure",
                ));
            }
            sync_dir(dir)
        }

        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let edited = root.path().join("new-parent/nested");
        let source = from.join("extra.bin");
        let target = edited.join("extra.bin");
        let (mut manager, ownership) = flat_properties_fixture(root.path(), &from).await;
        let db = manager.db.clone();
        let patch = save_dir_patch(&db, &edited).await;
        let outcome = publish_flat(&manager, patch, false, reject_new_parent).await;
        let move_key = outcome.plan.key();
        assert_eq!(std::fs::read(&target).unwrap(), b"torrent");
        assert!(
            manager
                .finish_task_edit(outcome)
                .await
                .unwrap_err()
                .contains("injected destination ancestor sync failure")
        );
        assert_eq!(
            db.load_task_by_id(TASK_ID).await.unwrap().unwrap().save_dir,
            from.to_str().unwrap()
        );
        assert_eq!(
            db.get_config(OWNERSHIP_KEY).await.unwrap().as_deref(),
            Some(ownership.as_str())
        );
        assert_eq!(std::fs::read(source).unwrap(), b"torrent");
        assert!(!target.exists());
        assert!(db.get_config(&move_key).await.unwrap().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn flat_properties_cleanup_replays_absent_unlink_after_source_sync_failure() {
        use task_edit::storage::{recover, recover_with};

        fn reject_target(dir: &Path) -> std::io::Result<()> {
            if dir.ends_with("edited") {
                return Err(std::io::Error::other(
                    "injected cleanup destination sync failure",
                ));
            }
            sync_dir(dir)
        }

        fn reject_source(dir: &Path) -> std::io::Result<()> {
            if dir.ends_with("from") {
                return Err(std::io::Error::other(
                    "injected cleanup source sync failure",
                ));
            }
            sync_dir(dir)
        }

        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let edited = root.path().join("edited");
        let source = from.join("extra.bin");
        let target = edited.join("extra.bin");
        let (manager, _) = flat_properties_fixture(root.path(), &from).await;
        let db = &manager.db;
        let patch = save_dir_patch(db, &edited).await;
        let mut outcome = publish_flat_copy(&manager, patch).await;
        let move_key = outcome.plan.key();
        db.commit_task_edit(&outcome.session.edit, Some(&mut outcome.plan))
            .await
            .unwrap();
        drop(outcome);

        // Simulate an older publisher that did not record directory proofs.
        let raw = db.get_config(&move_key).await.unwrap().unwrap();
        let mut legacy: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let flat = legacy["flat"].as_object_mut().unwrap();
        flat.remove("directories");
        flat.remove("cleanup_armed");
        db.set_config(&move_key, &legacy.to_string()).await.unwrap();
        assert!(
            recover_with(db, reject_target)
                .await
                .unwrap_err()
                .contains("injected cleanup destination sync failure")
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"torrent");
        assert!(db.get_config(&move_key).await.unwrap().is_some());

        sqlx::query(
            "CREATE TRIGGER reject_legacy_cleanup_arm BEFORE UPDATE OF value ON config \
             WHEN NEW.key = 'task_edit_move_flat-properties' \
             AND json_extract(NEW.value, '$.flat.cleanup_armed') = 1 \
             BEGIN SELECT RAISE(ABORT, 'injected legacy cleanup arm failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert!(
            recover(db)
                .await
                .unwrap_err()
                .contains("injected legacy cleanup arm failure")
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"torrent");
        sqlx::query("DROP TRIGGER reject_legacy_cleanup_arm")
            .execute(db.pool())
            .await
            .unwrap();

        assert!(
            recover_with(db, reject_source)
                .await
                .unwrap_err()
                .contains("injected cleanup source sync failure")
        );
        assert!(!source.exists());
        assert!(db.get_config(&move_key).await.unwrap().is_some());

        let offline = root.path().join("offline");
        std::fs::rename(&from, &offline).unwrap();
        std::fs::create_dir(&from).unwrap();
        assert!(recover(db).await.unwrap_err().contains("original storage"));
        assert!(db.get_config(&move_key).await.unwrap().is_some());
        std::fs::remove_dir(&from).unwrap();
        std::fs::rename(offline, from).unwrap();

        assert!(
            recover_with(db, reject_source)
                .await
                .unwrap_err()
                .contains("injected cleanup source sync failure")
        );
        assert!(db.get_config(&move_key).await.unwrap().is_some());
        recover(db).await.unwrap();
        assert!(db.get_config(&move_key).await.unwrap().is_none());
        assert_eq!(std::fs::read(target).unwrap(), b"torrent");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn flat_properties_windows_rollback_recovers_tunneled_copy() {
        use std::{fs::FileTimes, os::windows::fs::FileTimesExt as _, time::SystemTime};

        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let source = from.join("extra.bin");
        let (manager, ownership) = flat_properties_fixture(root.path(), &from).await;
        let db = &manager.db;
        for replace_target in [false, true] {
            let edited = root.path().join(if replace_target {
                "foreign"
            } else {
                "tunneled"
            });
            let target = edited.join("extra.bin");
            let patch = save_dir_patch(db, &edited).await;
            let outcome = publish_flat_copy(&manager, patch).await;
            let move_key = outcome.plan.key();
            drop(outcome);
            let published = FlatFileStamp::read(&target).unwrap().unwrap();
            if replace_target {
                // Keep the published incarnation alive so the new file must
                // have a different file ID, even though its bytes are identical.
                std::fs::rename(&target, edited.join("displaced")).unwrap();
                std::fs::write(&target, b"torrent").unwrap();
            }
            let file = std::fs::File::options().write(true).open(&target).unwrap();
            // Reproduce the timestamp difference deterministically, without
            // relying on the size or timing of the NTFS tunneling cache.
            file.set_times(FileTimes::new().set_created(SystemTime::UNIX_EPOCH))
                .unwrap();
            drop(file);
            assert!(!published.same_owner(&FlatFileStamp::read(&target).unwrap().unwrap()));

            task_edit::storage::recover(db).await.unwrap();
            assert_eq!(std::fs::read(&source).unwrap(), b"torrent");
            if replace_target {
                assert_eq!(std::fs::read(&target).unwrap(), b"torrent");
                assert_eq!(std::fs::read(edited.join("displaced")).unwrap(), b"torrent");
            } else {
                assert!(!target.exists());
                let retry = save_dir_patch(db, &edited).await;
                let retry = publish_flat_copy(&manager, retry).await;
                drop(retry);
                task_edit::storage::recover(db).await.unwrap();
                assert!(!target.exists());
            }
            assert!(db.get_config(&move_key).await.unwrap().is_none());
            assert_eq!(
                db.get_config(OWNERSHIP_KEY).await.unwrap().as_deref(),
                Some(ownership.as_str())
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn flat_properties_windows_failed_publication_arm_leaves_public_name_untouched() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let edited = root.path().join("edited");
        let target = edited.join("extra.bin");
        let (manager, _) = flat_properties_fixture(root.path(), &from).await;
        let db = &manager.db;
        sqlx::query(
            "CREATE TRIGGER reject_publication_arm BEFORE UPDATE OF value ON config \
             WHEN NEW.key = 'task_edit_move_flat-properties' \
             AND json_type(OLD.value, '$.flat.files') = 'object' \
             BEGIN SELECT RAISE(ABORT, 'injected Windows publication arm failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let patch = save_dir_patch(db, &edited).await;
        let outcome = publish_flat(&manager, patch, true, sync_dir).await;
        assert!(
            outcome
                .result
                .as_ref()
                .unwrap_err()
                .contains("injected Windows publication arm failure")
        );
        let move_key = outcome.plan.key();
        drop(outcome);
        assert!(!target.exists());
        // Simulate another process filling the public name before replay.
        std::fs::write(&target, b"foreign").unwrap();
        task_edit::storage::recover(db).await.unwrap();
        assert_eq!(std::fs::read(from.join("extra.bin")).unwrap(), b"torrent");
        assert_eq!(std::fs::read(&target).unwrap(), b"foreign");
        assert_eq!(
            std::fs::read_dir(&edited)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>(),
            [target]
        );
        assert!(db.get_config(&move_key).await.unwrap().is_none());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn flat_properties_windows_existing_storage_retires_without_volume_flush() {
        use std::{fs::FileTimes, os::windows::fs::FileTimesExt as _, time::SystemTime};

        use task_edit::storage::recover_with;

        fn reject_volume_flush(_: &Path) -> std::io::Result<()> {
            Err(std::io::Error::other("injected unavailable volume flush"))
        }

        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let edited = root.path().join("edited");
        let source = from.join("extra.bin");
        let target = edited.join("extra.bin");
        let (manager, _) = flat_properties_fixture(root.path(), &from).await;
        std::fs::create_dir(&edited).unwrap();
        let db = &manager.db;
        let patch = save_dir_patch(db, &edited).await;
        let mut outcome = publish_flat(&manager, patch, false, reject_volume_flush).await;
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        let move_key = outcome.plan.key();
        db.commit_task_edit(&outcome.session.edit, Some(&mut outcome.plan))
            .await
            .unwrap();
        drop(outcome);

        let raw = db.get_config(&move_key).await.unwrap().unwrap();
        let journal: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let token = journal["flat"]["files"][target.to_str().unwrap()]["windows"]["token"].clone();
        let id = uuid::Uuid::from_bytes(serde_json::from_value(token).unwrap());
        let tombstone = from.join(format!(".fluxdown-flat-edit-{id}-retired"));

        let source_stamp = FlatFileStamp::read(&source).unwrap().unwrap();
        std::fs::write(&tombstone, b"foreign").unwrap();
        assert!(recover_with(db, reject_volume_flush).await.is_err());
        assert_eq!(std::fs::read(&tombstone).unwrap(), b"foreign");
        assert_eq!(std::fs::read(&source).unwrap(), b"torrent");
        std::fs::remove_file(&tombstone).unwrap();

        sqlx::query(
            "CREATE TRIGGER reject_flat_retired BEFORE UPDATE OF value ON config \
             WHEN NEW.key = 'task_edit_move_flat-properties' \
             BEGIN SELECT RAISE(ABORT, 'injected retirement receipt failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert!(
            recover_with(db, reject_volume_flush)
                .await
                .unwrap_err()
                .contains("injected retirement receipt failure")
        );
        assert!(!source.exists());
        assert_eq!(std::fs::read(&tombstone).unwrap(), b"torrent");
        assert_eq!(
            db.get_config(&move_key).await.unwrap().as_deref(),
            Some(raw.as_str())
        );
        // Force the creation time mismatch even when timestamp tunneling is disabled.
        let retired = std::fs::File::options()
            .write(true)
            .open(&tombstone)
            .unwrap();
        retired
            .set_times(FileTimes::new().set_created(SystemTime::UNIX_EPOCH))
            .unwrap();
        drop(retired);
        assert!(!source_stamp.same_owner(&FlatFileStamp::read(&tombstone).unwrap().unwrap()));

        sqlx::query("DROP TRIGGER reject_flat_retired")
            .execute(db.pool())
            .await
            .unwrap();

        recover_with(db, reject_volume_flush).await.unwrap();
        assert!(!source.exists());
        assert!(!tombstone.exists());
        assert_eq!(std::fs::read(target).unwrap(), b"torrent");
        assert!(db.get_config(&move_key).await.unwrap().is_none());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn flat_properties_windows_publishes_missing_ancestors_without_volume_flush() {
        use task_edit::storage::recover_with;

        fn reject_volume_flush(_: &Path) -> std::io::Result<()> {
            Err(std::io::Error::other("injected unavailable volume flush"))
        }

        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        let missing = root.path().join("new-parent");
        let edited = missing.join("nested").join("edited");
        let moved = root.path().join("moved");
        let source = from.join("extra.bin");
        let target = edited.join("extra.bin");
        let (mut manager, _) = flat_properties_fixture(root.path(), &from).await;
        std::fs::create_dir(&moved).unwrap();
        let db = manager.db.clone();

        let patch = save_dir_patch(&db, &edited).await;
        let mut outcome = publish_flat(&manager, patch, false, reject_volume_flush).await;
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(std::fs::read(&source).unwrap(), b"torrent");
        assert_eq!(std::fs::read(&target).unwrap(), b"torrent");
        let move_key = outcome.plan.key();
        db.commit_task_edit(&outcome.session.edit, Some(&mut outcome.plan))
            .await
            .unwrap();
        drop(outcome);

        let raw = db.get_config(&move_key).await.unwrap().unwrap();
        let journal: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let token = journal["flat"]["files"][target.to_str().unwrap()]["windows"]["token"].clone();
        let id = uuid::Uuid::from_bytes(serde_json::from_value(token).unwrap());
        let tombstone = from.join(format!(".fluxdown-flat-edit-{id}-retired"));
        // Simulate an interruption after moving the source to its tombstone
        // but before saving the result of the namespace barrier.
        std::fs::rename(&source, &tombstone).unwrap();
        recover_with(&db, reject_volume_flush).await.unwrap();
        assert!(!source.exists());
        assert!(!tombstone.exists());
        assert!(db.get_config(&move_key).await.unwrap().is_none());
        assert_eq!(std::fs::read(&target).unwrap(), b"torrent");

        let BtMoveStart::Started(job) = manager
            .begin_bt_move(TASK_ID, moved.to_str().unwrap(), false)
            .await
            .unwrap()
        else {
            panic!("paused torrent should start a storage move");
        };
        manager.finish_bt_move(job.await).await.unwrap();
        assert!(!target.exists());
        assert_eq!(std::fs::read(moved.join("extra.bin")).unwrap(), b"torrent");
    }
}
