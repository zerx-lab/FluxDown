//! 浏览器代管下载与离线交付续签。

use super::DownloadManager;
use super::create::task_url_protocol;
use super::deletion::BatchDeleteMode;
use super::deletion::remove_deleted_task_files;
use super::download_temp_path;
use crate::db::Db;
use crate::db::NewTaskRow;
use crate::downloader;
use crate::error::DbError;
use crate::events::EngineEvent;
use crate::logger::log_info;
use crate::model::TaskInfo;
use crate::naming;
use std::path::Path;
use std::path::PathBuf;
use uuid::Uuid;

/// Whether [`DownloadManager::renew_offline_delivery`] committed an issuance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OfflineRenewalOutcome {
    Renewed,
    /// A failed task still has a worker or edit in flight; nothing changed.
    TaskBusy,
    /// A temporary file lease was busy; no task state or files changed.
    PublicationBusy,
    /// The retained video changed before the new addresses could be installed.
    TargetChanged,
}

pub(super) async fn recover_offline_audio(
    db: &Db,
    id: &str,
) -> Result<(), crate::error::DownloadError> {
    use crate::error::DownloadError;
    use crate::file_hash::PersistentFileVersion;

    let intent = db.offline_audio_cleanup(id).await?;
    if intent.is_empty() {
        return Ok(());
    }
    let (path, expected): (PathBuf, PersistentFileVersion) =
        serde_json::from_str(&intent).map_err(|_| DownloadError::UnverifiedSource)?;
    match crate::temp_file_guard::TempFileGuard::acquire(&path, id).await {
        Ok(_lease) => match tokio::fs::symlink_metadata(&path).await {
            Ok(meta) if meta.is_file() => {
                if PersistentFileVersion::capture(&path).await?.as_ref() != Some(&expected) {
                    return Err(DownloadError::UnverifiedSource);
                }
                tokio::fs::remove_file(&path).await?;
            }
            Ok(_) => return Err(DownloadError::UnverifiedSource),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        },
        Err(DownloadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    db.finish_offline_audio_cleanup(id, &intent).await?;
    Ok(())
}

/// 浏览器代管下载（POST / `blob:` / `data:`）的创建参数。
/// 浏览器用已收到的响应流或内存数据直接落盘，引擎只负责建任务、镜像进度、
/// 落盘后原子归档与发布标准完成/失败事件，绝不二次提交请求。
#[derive(Debug, Clone)]
pub struct BrowserDownloadStartSpec {
    pub url: String,
    pub file_name: String,
    pub save_dir: String,
    pub queue_id: String,
    pub referrer: String,
    pub total_bytes: i64,
    /// 非 GET 方法名（如 `"POST"`）；空串 = `blob:`/`data:` 等无 HTTP 方法来源。
    pub request_method: String,
    pub category_route: Option<crate::category_route::CategoryRoute>,
}

pub(super) struct BrowserHostedTask {
    pub(super) base_dir: String,
    pub(super) category_route: Option<crate::category_route::CategoryRoute>,
    pub(super) last_bytes: i64,
    last_tick: std::time::Instant,
    /// 归档进行中；登记被移除（删除任务）即取消搬移。
    pub(super) archiving: Option<super::browser_archive::Archiving>,
}

pub(super) fn is_browser_only_scheme(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("blob:") || lower.starts_with("data:")
}

impl DownloadManager {
    /// 登记一条由浏览器直接落盘的下载任务（POST 表单响应 / `blob:` / `data:`）。
    /// 初始状态为 `Downloading(1)`，发布 `TaskChanged` + `TaskCreated`，以便进度窗与
    /// 系统完成通知按 `1 → 3` 标准状态机原生生效。
    pub async fn start_browser_download(
        &mut self,
        spec: BrowserDownloadStartSpec,
    ) -> Result<String, String> {
        let db_error = |error: DbError| format!("db: {error:#}");
        let raw_name = spec.file_name.trim();
        let clean_name = if raw_name.is_empty() {
            "download".to_owned()
        } else {
            let sanitized = crate::naming::sanitize_filename(raw_name);
            if sanitized.is_empty() {
                "download".to_owned()
            } else {
                sanitized
            }
        };
        let mut route = spec.category_route;
        let initial_dir = if let Some(route_ref) = &mut route {
            route_ref.base_dir.clone_from(&spec.save_dir);
            route_ref
                .save_dir_for(&clean_name, &spec.url, &spec.url)
                .map_or_else(|| spec.save_dir.clone(), str::to_owned)
        } else {
            spec.save_dir.clone()
        };
        let route_col = route
            .as_ref()
            .and_then(|r| r.to_column().ok())
            .unwrap_or_default();
        let method_norm = crate::request_spec::persisted_request_method(Some(&spec.request_method));
        let task_id = uuid::Uuid::new_v4().to_string();
        let row = crate::db::NewTaskRow {
            id: &task_id,
            url: &spec.url,
            file_name: &clean_name,
            name_inferred: false,
            save_dir: &initial_dir,
            segments: 1,
            status: 1,
            queue_id: &spec.queue_id,
            referrer: &spec.referrer,
            category_route: &route_col,
            request_method: &method_norm,
            ..Default::default()
        };
        let inserted = self
            .db
            .insert_new_tasks(&[row], None)
            .await
            .map_err(db_error)?;
        let mut task = inserted
            .into_iter()
            .next()
            .ok_or_else(|| "browser download task insert returned no row".to_owned())?;
        if spec.total_bytes > 0 {
            self.db
                .update_task_total_bytes(&task_id, spec.total_bytes)
                .await
                .map_err(db_error)?;
            task.total_bytes = spec.total_bytes;
        }
        // 归档落位之前文件还在浏览器手里：这个名字只是期望值，不能认领同名的别人的文件。
        self.db
            .set_browser_output_placed(&task_id, false)
            .await
            .map_err(db_error)?;
        task.file_clear_state = crate::model::FileClearState::RestartPending;
        self.browser_hosted_tasks.insert(
            task_id.clone(),
            BrowserHostedTask {
                base_dir: spec.save_dir,
                category_route: route,
                last_bytes: 0,
                last_tick: std::time::Instant::now(),
                archiving: None,
            },
        );
        self.sink
            .emit(EngineEvent::TaskChanged(Box::new(task.clone())));
        let created =
            self.webhook_event_from_task(crate::model::WebhookEventKind::TaskCreated, &task);
        self.emit_task_event(created);
        log_info!(
            "[manager] browser-hosted download started: {} ({}, method={})",
            task_id,
            task.file_name,
            if method_norm.is_empty() {
                "browser"
            } else {
                &method_norm
            }
        );
        Ok(task_id)
    }

    /// 镜像浏览器代管下载的实时进度。返回 `false` 表示该任务已被用户在 FluxDown 侧
    /// 删除/取消，调用方（扩展）应立即取消对应的浏览器下载。
    pub async fn report_browser_download_progress(
        &mut self,
        task_id: &str,
        downloaded_bytes: i64,
        total_bytes: i64,
        speed: Option<i64>,
    ) -> bool {
        let Some(hosted) = self.browser_hosted_tasks.get_mut(task_id) else {
            return false;
        };
        // 浏览器已报告完成、正在归档：迟到的进度已过时，也不得撤掉登记（那会取消搬移）。
        if hosted.archiving.is_some() {
            return true;
        }
        let downloaded = downloaded_bytes.max(0);
        let total = total_bytes.max(0);
        let now = std::time::Instant::now();
        let computed_speed = speed.unwrap_or_else(|| {
            let dt = now.duration_since(hosted.last_tick).as_secs_f64();
            let delta = downloaded.saturating_sub(hosted.last_bytes);
            if dt > 0.05 && delta > 0 {
                (delta as f64 / dt) as i64
            } else {
                0
            }
        });
        hosted.last_bytes = downloaded;
        hosted.last_tick = now;

        let Ok(Some(task)) = self.db.load_task_by_id(task_id).await else {
            self.browser_hosted_tasks.remove(task_id);
            return false;
        };
        let effective_total = if total > 0 { total } else { task.total_bytes };
        self.sink.emit(EngineEvent::TaskProgress {
            task_id: task_id.to_owned(),
            status: 1,
            downloaded_bytes: downloaded,
            total_bytes: effective_total,
            speed: computed_speed.max(0),
            file_name: task.file_name,
            save_dir: task.save_dir,
            url: task.url,
            error_message: String::new(),
            upload_speed_bps: 0,
            uploaded_bytes: 0,
            seeding_status: 0,
            seeding_message: String::new(),
            seeding_time_secs: 0,
        });
        true
    }

    /// 浏览器代管下载中断或失败。若 `cancelled == true`（用户在浏览器侧主动取消），
    /// 清理任务记录而不触发失败系统通知，避免骚扰用户。
    pub async fn fail_browser_download(
        &mut self,
        task_id: &str,
        error: &str,
        cancelled: bool,
    ) -> Result<(), String> {
        // 浏览器已报告完成、正在归档：之后的中断消息已过时。
        if self
            .browser_hosted_tasks
            .get(task_id)
            .is_some_and(|hosted| hosted.archiving.is_some())
        {
            return Ok(());
        }
        let Some(hosted) = self.browser_hosted_tasks.remove(task_id) else {
            return Ok(());
        };
        if cancelled {
            if let Err(err) = self.db.delete_task(task_id).await {
                crate::logger::report_warning(
                    "download-manager",
                    "delete cancelled browser-hosted task",
                    &err,
                );
            }
            self.send_tasks_snapshot().await;
            return Ok(());
        }
        self.mark_browser_download_failed(task_id, error, Some(hosted.last_bytes))
            .await
            .map_err(|err| format!("db: {err:#}"))
    }

    pub(super) async fn mark_browser_download_failed(
        &mut self,
        task_id: &str,
        error: &str,
        last_bytes: Option<i64>,
    ) -> Result<(), DbError> {
        let msg = if error.trim().is_empty() {
            "browser download failed"
        } else {
            error.trim()
        };
        // report_browser_download_progress 只发实时进度不写库；落失败前同步最后进度，
        // 避免 TaskChanged 覆盖 UI 行时进度条从 99%/100% 瞬间跳回 0%。
        if let Some(bytes) = last_bytes.filter(|&bytes| bytes > 0) {
            self.db.update_task_progress(task_id, bytes).await?;
        }
        self.db.update_task_status(task_id, 4, msg).await?;
        if let Ok(Some(failed)) = self.db.load_task_by_id(task_id).await {
            self.sink
                .emit(EngineEvent::TaskChanged(Box::new(failed.clone())));
            let event =
                self.webhook_event_from_task(crate::model::WebhookEventKind::TaskFailed, &failed);
            self.emit_task_event(event);
        }
        Ok(())
    }

    /// Save the page from a failed HTTP download as a separate, HTML-only task.
    /// Each call creates a new copy of the page as it is served at that time.
    pub async fn save_html_response(&mut self, task_id: &str) -> Result<String, String> {
        let db_error = |error: DbError| format!("db: {error:#}");
        let source = self
            .db
            .load_task_by_id(task_id)
            .await
            .map_err(db_error)?
            .ok_or("not-found")?;
        if source.status != 4
            || source.html_only
            || !downloader::can_save_html_failure(&source.error_message)
            || crate::auth::site_key(&source.url).is_none()
        {
            return Err("not-an-html-failure".into());
        }
        let method = self
            .db
            .load_task_request_method(task_id)
            .await
            .map_err(db_error)?;
        let replay = if method.is_empty() {
            None
        } else {
            Some(
                self.replayable_requests
                    .get(task_id)
                    .filter(|request| request.method == method)
                    .cloned()
                    .ok_or("browser-request-unavailable")?,
            )
        };
        let task = self.insert_html_task(source, &method).await?;
        let new_id = task.task_id.clone();
        if let Some(replay) = replay {
            self.replayable_requests.insert(new_id.clone(), replay);
        }
        let created = self.webhook_task_event(
            crate::model::WebhookEventKind::TaskCreated,
            crate::model::WebhookTask {
                id: new_id.clone(),
                file_name: task.file_name.clone(),
                url: task.url.clone(),
                save_dir: task.save_dir.clone(),
                total_bytes: 0,
                status: 0,
                error_message: String::new(),
            },
            &task.queue_id,
        );
        if !self.suppress_bulk_broadcasts {
            self.sink.emit(EngineEvent::TaskChanged(Box::new(task)));
        }
        self.emit_task_event(created);
        self.resume_task_inner(&new_id).await;
        Ok(new_id)
    }

    async fn insert_html_task(
        &self,
        mut source: TaskInfo,
        method: &str,
    ) -> Result<TaskInfo, String> {
        let db_error = |error: DbError| format!("db: {error:#}");
        let (mut cookies, referrer, mut headers) =
            crate::task_edit::stored_context(&self.db, &source)
                .await
                .map_err(db_error)?;
        source.task_id = Uuid::now_v7().to_string();
        let profile =
            crate::task_edit::protect_request_context(&source, &mut cookies, &mut headers);
        let properties = crate::model::TaskProperties {
            user_agent: source.properties.user_agent,
            auth_ref: source.properties.auth_ref,
            fresh_download: source.properties.fresh_download,
            credential_ref: profile
                .as_ref()
                .map(|profile| profile.auth_ref.clone())
                .unwrap_or_default(),
            ..Default::default()
        };
        let properties = serde_json::to_string(&properties).map_err(|error| error.to_string())?;
        let headers = serde_json::to_string(&headers).map_err(|error| error.to_string())?;
        let safe_name = naming::sanitize_filename(&source.file_name);
        let stem = Path::new(&safe_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.is_empty())
            .unwrap_or("page");
        let file_name = naming::sanitize_filename(&format!("{stem}.html"));
        let row = NewTaskRow {
            id: &source.task_id,
            url: &source.url,
            file_name: &file_name,
            save_dir: &source.save_dir,
            segments: 1,
            proxy_url: &source.proxy_url,
            queue_id: &source.queue_id,
            ignore_tls_errors: source.ignore_tls_errors,
            referrer: &referrer,
            extra_headers_json: &headers,
            origin_url: &source.origin_url,
            // Replay the stored request as-is: no resolver binding, so resume never re-resolves.
            resolver_plugin_id: "",
            resolver_item: "",
            request_method: method,
            html_only: true,
            edit_properties: Some(&properties),
            inline_credentials: profile.as_ref(),
            ..Default::default()
        };
        self.db
            .insert_new_tasks(&[row], None)
            .await
            .map_err(db_error)?
            .pop()
            .ok_or_else(|| "created task is missing".into())
    }

    /// 浏览器代管/POST 任务无法由引擎恢复：以指定稳定消息落为失败并通知宿主
    /// （进度不清，用户回浏览器重新发起即可）。不会自动重试，所以要补发任务行，只有进度帧时
    /// 客户端会一直当它在等重试。
    pub(super) async fn fail_unresumable_browser_task(
        &mut self,
        task_id: &str,
        task: &TaskInfo,
        msg: &str,
    ) {
        if let Err(error) = self.db.update_task_status(task_id, 4, msg).await {
            crate::logger::report_error("download-manager", "persist task state", &error);
        }
        self.sink.emit(EngineEvent::TaskProgress {
            task_id: task_id.to_string(),
            status: 4,
            downloaded_bytes: task.downloaded_bytes,
            total_bytes: task.total_bytes,
            speed: 0,
            file_name: task.file_name.clone(),
            save_dir: task.save_dir.clone(),
            url: task.url.clone(),
            error_message: msg.to_string(),
            upload_speed_bps: 0,
            uploaded_bytes: task.uploaded_bytes,
            seeding_status: task.seeding_status,
            seeding_message: task.seeding_message.clone(),
            seeding_time_secs: task.seeding_time_secs,
        });
        self.announce_failure(task_id).await;
    }

    /// Install fresh delivery URLs without trusting their bytes to match an old partial.
    pub async fn renew_offline_delivery(
        &mut self,
        task_id: &str,
        expected_revision: i64,
        primary: Option<crate::model::OfflineDeliverySource>,
        audio: Option<crate::model::OfflineDeliverySource>,
    ) -> Result<OfflineRenewalOutcome, String> {
        fn checked(
            mut source: crate::model::OfflineDeliverySource,
        ) -> Result<crate::model::OfflineDeliverySource, String> {
            let url = reqwest::Url::parse(&source.url).map_err(|_| "invalid-url")?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || crate::url_kind::is_hls_url(url.as_str())
                || crate::url_kind::is_dash_url(url.as_str())
            {
                return Err("invalid-url".into());
            }
            if source.headers.iter().any(|(name, value)| {
                !name
                    .get(..2)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-"))
                    || reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err()
                    || reqwest::header::HeaderValue::from_str(value).is_err()
            }) {
                return Err("invalid-delivery-headers".into());
            }
            source.url = url.to_string();
            Ok(source)
        }

        let task = self
            .db
            .load_task_by_id(task_id)
            .await
            .map_err(|e| format!("db: {e}"))?
            .ok_or("not-found")?;
        if task.offline_failure_revision != expected_revision {
            return Err("offline-attempt-changed".into());
        }
        if task.status != 4
            || task.error_message.is_empty()
            || task_url_protocol(&task.url) != Some("http")
            || !task.properties.auth_ref.is_empty()
            || !task.properties.credential_ref.is_empty()
            || !self
                .db
                .is_task_unattended(task_id)
                .await
                .map_err(|e| format!("db: {e}"))?
        {
            return Err("offline-task-not-renewable".into());
        }
        if self.redownload_worker_generation(task_id).is_some()
            || self.edit_jobs.is_running(task_id)
            || self.relocation_pending(task_id).await
        {
            return Ok(OfflineRenewalOutcome::TaskBusy);
        }
        let has_audio = self
            .db
            .load_audio_url(task_id)
            .await
            .map_err(|e| format!("db: {e}"))?
            .is_some();
        if has_audio != audio.is_some() || (primary.is_none() && audio.is_none()) {
            return Err("audio-unsupported".into());
        }
        let primary = primary.map(checked).transpose()?;
        let audio = audio.map(checked).transpose()?;
        let primary_url = primary
            .as_ref()
            .map_or(task.url.as_str(), |source| source.url.as_str());
        if audio
            .as_ref()
            .is_some_and(|source| source.url == primary_url)
        {
            return Err("invalid-url".into());
        }

        let db_error = |error: crate::error::DbError| format!("db: {error}");
        let video_bytes = if has_audio {
            self.db
                .offline_audio_renewal_base(task_id)
                .await
                .map_err(db_error)?
        } else {
            None
        };
        if primary.is_none() != video_bytes.is_some() {
            // The retained video may have changed since the agent queried the target.
            return Ok(OfflineRenewalOutcome::TargetChanged);
        }
        let retained_primary = if video_bytes.is_some() {
            self.db
                .load_offline_delivery(task_id)
                .await
                .map_err(db_error)?
                .into_iter()
                .find(|source| source.url == primary_url)
        } else {
            None
        };
        let delivery = match (
            primary.as_ref().or(retained_primary.as_ref()),
            audio.as_ref(),
        ) {
            (Some(primary), Some(audio)) => serde_json::to_string(&[primary, audio]),
            (Some(source), None) | (None, Some(source)) => serde_json::to_string(&[source]),
            (None, None) => return Err("invalid-url".into()),
        }
        .map_err(|_| "invalid-delivery-headers")?;

        // Generic task progress includes completed video bytes and audio checkpoints.
        // It is not evidence for deleting the primary temporary file.
        let ids = [task.task_id];
        let mut plans = self
            .plan_batch_deletion(&ids, BatchDeleteMode::KeepOutputs)
            .await
            .map_err(|e| format!("db: {e}"))?;
        let mut files = plans.files.remove(task_id).ok_or("not-found")?;
        let owned = self
            .db
            .load_cleanup_task(task_id)
            .await
            .map_err(db_error)?
            .ok_or("not-found")?;
        let primary_path = download_temp_path(&files.save_dir, &files.file_name);
        files.owns_partial = files.owns_partial
            && video_bytes.is_none()
            && self
                .db
                .dash_pair_video_bytes(task_id)
                .await
                .map_err(db_error)?
                .is_none()
            && (files.checksum_claim.is_some()
                || primary_path.file_name().and_then(|name| name.to_str())
                    == Some(owned.http_partial_name.as_str())
                || (!has_audio
                    && owned.audio_partial_name.is_empty()
                    && owned.audio_output_name.is_empty()
                    && self
                        .db
                        .has_written_segment_checkpoint(task_id)
                        .await
                        .map_err(db_error)?));
        let primary_lease = if files.owns_partial {
            match Self::offline_partial_lease(&primary_path, task_id).await {
                Ok(lease) => lease,
                Err(crate::error::DownloadError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    return Ok(OfflineRenewalOutcome::PublicationBusy);
                }
                Err(error) => return Err(error.to_string()),
            }
        } else {
            None
        };
        files.owns_partial = primary_lease.is_some();
        let audio_lease = if let Some(path) = files.audio_paths[0].as_ref() {
            match Self::offline_partial_lease(path, task_id).await {
                Ok(lease) => lease,
                Err(crate::error::DownloadError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    return Ok(OfflineRenewalOutcome::PublicationBusy);
                }
                Err(error) => return Err(error.to_string()),
            }
        } else {
            None
        };
        // A lease excludes other writers now, not a replacement since the last write.
        let cleanup = if audio_lease.is_some()
            && let Some(path) = files.audio_paths[0].take()
        {
            let Some(version) = self
                .db
                .verified_audio_partial(task_id, &path)
                .await
                .map_err(db_error)?
            else {
                return Ok(OfflineRenewalOutcome::TargetChanged);
            };
            if video_bytes.is_some() {
                serde_json::to_string(&(path, version)).map_err(|e| e.to_string())?
            } else {
                files.audio_paths[0] = Some(path);
                String::new()
            }
        } else {
            String::new()
        };
        if audio_lease.is_none() {
            files.audio_paths[0] = None;
        }
        if !self
            .db
            .reset_offline_delivery(
                task_id,
                expected_revision,
                primary_url,
                audio.as_ref().map_or("", |source| &source.url),
                &delivery,
                video_bytes.map(|bytes| (bytes, cleanup.as_str())),
            )
            .await
            .map_err(|e| format!("db: {e}"))?
        {
            return Err("offline-attempt-changed".into());
        }
        // Only unlink after the durable reset; cleanup failure must not make
        // an already committed issuance look uncommitted.
        if let Err(error) = remove_deleted_task_files(task_id, &files, None).await {
            crate::logger::report_warning(
                "download-manager",
                "clean renewed offline partial",
                &error,
            );
        }
        if !cleanup.is_empty()
            && let Err(error) = recover_offline_audio(&self.db, task_id).await
        {
            crate::logger::report_warning(
                "download-manager",
                "defer renewed audio cleanup",
                &error,
            );
        }
        drop((primary_lease, audio_lease));
        self.checksum_preludes.remove(task_id);
        self.replayable_requests.remove(task_id);
        self.hls_sessions.remove(task_id);
        self.queue.pending.reload_on_start(task_id);
        self.resume_restarted_task(task_id, video_bytes.unwrap_or(0))
            .await;
        Ok(OfflineRenewalOutcome::Renewed)
    }

    async fn offline_partial_lease(
        path: &Path,
        task_id: &str,
    ) -> Result<Option<crate::temp_file_guard::TempFileGuard>, crate::error::DownloadError> {
        let lease = match crate::temp_file_guard::TempFileGuard::acquire(path, task_id).await {
            Ok(lease) => lease,
            Err(crate::error::DownloadError::Io(error))
                if error.kind() == std::io::ErrorKind::NotFound =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        match tokio::fs::symlink_metadata(path).await {
            Ok(metadata) => Ok(metadata.is_file().then_some(lease)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}
