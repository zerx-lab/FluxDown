//! 恢复：从库里的任务事实产出 [`LaunchPlan`]。

#[cfg(feature = "bt")]
use std::path::PathBuf;

use futures_util::future::BoxFuture;

#[cfg(feature = "bt")]
use super::BtPlan;
use super::{ClaimPlan, HttpPlan, LaunchPlan, RunSlot};
#[cfg(feature = "bt")]
use crate::bt_downloader::{self, TorrentSource};
use crate::db::SourceChange;
use crate::download_manager::{
    BT_DISABLED_MESSAGE, ChecksumPartial, DownloadManager, ReplayableRequest, ReservedTempPath,
    StartOrigin, checksum_partial_owned, checksum_temp_path, finish_checksum_claim,
    is_browser_only_scheme, is_bt_url, is_ed2k_url, task_url_protocol,
};
#[cfg(feature = "bt")]
use crate::download_manager::{is_torrent_file_url, resolve_bt_custom_name};
use crate::downloader;
use crate::file_exists::ExistsDecision;
use crate::file_exists::FileExistsBehavior;
use crate::logger::{log_info, log_warn};
use crate::model::{FileClearState, TaskInfo};
use crate::protocol_proxy::DownloadProtocol;
use crate::segment_coordinator::is_single_conn_domain;

/// 恢复前插件给出的新来源；没有插件参与时为缺省值。
#[derive(Default)]
struct ResolvedSource {
    patch: Option<(String, crate::intercept::RequestPatch)>,
    range_supported: bool,
    /// 一次性 / 防探测直链：探测会作废它。
    ephemeral: bool,
    total_bytes: i64,
}

/// 恢复一个非 BT 任务所需的已读事实。
struct HttpResume {
    task: TaskInfo,
    source_url: String,
    source_change: SourceChange,
    /// 请求事务已由插件整体替换，库里的来源变化记录不再适用。
    request_replaced: bool,
    resolved: ResolvedSource,
    replay: Option<ReplayableRequest>,
    cookies: String,
    referrer: String,
    extra_headers: std::collections::HashMap<String, String>,
    segments: i32,
    audio_url: Option<String>,
    decision: ExistsDecision,
    fresh: bool,
}

impl DownloadManager {
    /// Internal: actually spawn the resume (no concurrency check).
    /// 返回擦除类型的 future，理由同 [`Self::do_start_task`]。
    pub(in crate::download_manager) fn do_resume_task<'a>(
        &'a mut self,
        task_id: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(self.resume_run(task_id))
    }

    async fn resume_run(&mut self, task_id: &str) {
        if !self.recording_resume_allowed(task_id).await {
            return;
        }
        if self.browser_hosted_tasks.contains_key(task_id) {
            log_info!(
                "[manager] do_resume_task {}: task is actively hosted by browser",
                task_id
            );
            return;
        }
        #[cfg(feature = "bt")]
        if self.bt_rebuild.is_some() {
            match self.db.load_task_by_id(task_id).await {
                Ok(Some(task)) if is_bt_url(&task.url) => {
                    // 搬移没做完的任务不能启动：排进队列只会丢掉失败原因，出队后停在等待。
                    if !self.bt_move_pending(task_id).await {
                        self.queue_resume(task).await;
                    }
                    return;
                }
                Ok(_) => {}
                Err(error) => crate::logger::report_error(
                    "download-manager",
                    "load task while BT restarts",
                    &error,
                ),
            }
        }
        #[cfg(feature = "plugins")]
        self.pending_failure_diagnostics.remove(task_id);
        // 插件惰性解析守卫（体首，协议判定前）：命中 resolver 且非再入 → off-actor
        // resolve 后经 resume_applied 再入；对称占位防 resumeAll 并发双 resolve。
        // `resume_applied` 条目无条件在此取走：resolve 窗口内插件被卸载会清空 DB 绑定，
        // 此时丢弃已失效的解析结果、按原始链接继续（卸载语义），不让条目滞留。
        #[cfg(feature = "plugins")]
        let mut resolver_identity = String::new();
        #[cfg(feature = "plugins")]
        let plugin_applied: Option<crate::plugin::ResolveResult> = {
            let mut resolver = self.db.get_task_resolver(task_id).await.unwrap_or_default();
            if self
                .db
                .load_task_by_id(task_id)
                .await
                .is_ok_and(|row| row.is_some_and(|task| task.record_flv))
            {
                resolver.clear();
            }
            let reentered = self.resume_applied.remove(task_id);
            if resolver.is_empty() {
                // 二段解析任务（任务组成员）的链接是分享页，绝不能按原始链接下载：绑定为空
                // （旧版 fail-closed 建档 / 卸载清绑定 / 忽略插件重试）时按创建规则重新绑定，
                // 仍无可用插件则 fail-closed。再入结果属于已失效的绑定，一并丢弃。
                let second_stage = match self.db.get_task_resolver_item(task_id).await {
                    Ok(item) => !item.is_empty(),
                    Err(error) => {
                        crate::logger::report_error(
                            "download-manager",
                            "load resolver item for resume guard",
                            &error,
                        );
                        true
                    }
                };
                if second_stage {
                    match self.rebind_second_stage(task_id).await {
                        Some(identity) => {
                            self.begin_resolve_resume(task_id, identity).await;
                        }
                        None => self.fail_second_stage_unavailable(task_id).await,
                    }
                    return;
                }
                self.resolved_egress.remove(task_id);
                None
            } else if let Some(res) = reentered {
                resolver_identity = std::mem::take(&mut resolver);
                Some(res) // 再入
            } else {
                self.begin_resolve_resume(task_id, resolver).await;
                return;
            }
        };
        #[cfg_attr(not(feature = "plugins"), allow(unused_mut))]
        let (mut task, source_change) = match self.db.load_task_for_resume(task_id).await {
            Ok(Some(t)) => t,
            Ok(None) => {
                log_info!("[manager] do_resume_task: task {} not found in DB", task_id);
                return;
            }
            Err(e) => {
                log_info!(
                    "[manager] do_resume_task: DB error for task {}: {}",
                    task_id,
                    e
                );
                self.fail_start(task_id, format!("database error: {e}"), "", false)
                    .await;
                return;
            }
        };
        #[cfg(feature = "bt")]
        if is_bt_url(&task.url) && self.bt_move_pending(task_id).await {
            return;
        }
        if is_bt_url(&task.url) {
            match self.may_resume_drop(task_id).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    crate::logger::report_error(
                        "download-manager",
                        "check folder capacity",
                        &error,
                    );
                    return;
                }
            }
        }
        if !task.checksum.is_empty() {
            // An interrupted discard can make the in-memory checksum claim
            // unowned while the database still describes the invalid file.
            // Reconcile before deciding between a fresh start and a resume.
            match downloader::recover_http_checksum_discard(
                &self.db,
                task_id,
                &task.save_dir,
                &task.file_name,
            )
            .await
            {
                Ok(true) => {
                    task.downloaded_bytes = 0;
                    self.checksum_preludes.remove(task_id);
                }
                Ok(false) => {}
                Err(error) => {
                    self.fail_start(task_id, error.to_string(), &task.queue_id, false)
                        .await;
                    return;
                }
            }
        }
        let html_only = task.html_only;
        // 任务持久化的原始 URL（拦截上下文 `sourceUrl`），早于 resolver 改写。
        let source_url = task.url.clone();

        // 应用 resolve 改写；空 url = 放行（用原 url）。后续协议判定与下载均以
        // task.url 为准，因而自动重算 use_bt/hls/dash/ftp/ed2k。extra_headers/
        // audio_url/ephemeral 同样取出，在下方各自的落点应用——与 start 路径的
        // apply_resolve_to_queued 对称（缺一即 DASH 轨对丢音轨/鉴权直链丢头/
        // 一次性直链被 probe 作废）。
        #[cfg(feature = "plugins")]
        let plugin_resolved = plugin_applied.is_some();
        #[cfg(feature = "plugins")]
        let (
            plugin_patch,
            plugin_audio_url,
            plugin_ephemeral,
            plugin_total_bytes,
            plugin_range_supported,
        ) = if let Some(res) = plugin_applied {
            if !res.url.is_empty() {
                task.url = res.url;
            }
            // A from-zero restart already has a local name, which may have been edited
            // while queued. Resolve a fresh source, not a new name for that record.
            if task.file_clear_state != FileClearState::RestartPending
                && let Some(name) = res.file_name
                && !name.is_empty()
                && !html_only
            {
                task.file_name = name;
            }
            (
                (res.extra_headers.is_some() || res.request.is_some()).then(|| {
                    (
                        resolver_identity.clone(),
                        crate::intercept::RequestPatch {
                            replace_headers: res.extra_headers,
                            ..res.request.unwrap_or_default()
                        },
                    )
                }),
                res.audio_url.filter(|a| !a.is_empty()),
                res.ephemeral,
                res.total_bytes.unwrap_or(0),
                res.range_supported,
            )
        } else {
            (None, None, false, 0, false)
        };
        // 普通链接解析成了 BT，而会话正在重建：排队等它，届时重新解析。
        #[cfg(all(feature = "bt", feature = "plugins"))]
        if self.bt_rebuild.is_some() && is_bt_url(&task.url) {
            let resolved_url = std::mem::replace(&mut task.url, source_url);
            self.queue_resume_as(task, resolved_url).await;
            return;
        }

        // 浏览器 POST 接管的任务：请求体（常含令牌）不落库。同一引擎生命周期内仍在内存的
        // 请求事务（[`ReplayableRequest`]）原样重放并从 0 重下；不在（引擎已重启）时
        // 改发 GET（HEAD + Range 探测）对只收 POST 的端点必然 405，对表单端点则会下到
        // 错误内容，因此明确失败，提示回浏览器重新发起。插件 resolve 已给出新的请求
        // （`plugin_resolved`）时不受此限。
        #[cfg(feature = "plugins")]
        let request_replaced = plugin_resolved && !html_only;
        #[cfg(not(feature = "plugins"))]
        let request_replaced = false;
        let mut replay: Option<ReplayableRequest> = None;
        if is_browser_only_scheme(&task.url) {
            log_info!(
                "[manager] resume_task {}: browser-only URL ({}) cannot be fetched by engine",
                task_id,
                task.url
            );
            self.fail_unresumable_browser_task(
                task_id,
                &task,
                crate::error::BROWSER_ONLY_RESUME_MESSAGE,
            )
            .await;
            return;
        }
        if !request_replaced {
            match self.db.load_task_request_method(task_id).await {
                Ok(method) if !method.is_empty() => {
                    match self
                        .replayable_requests
                        .get(task_id)
                        .filter(|request| request.method == method)
                    {
                        Some(request) => {
                            log_info!(
                                "[manager] resume_task {}: replaying the captured {} request \
                                 from the start (non-GET responses cannot be range-resumed)",
                                task_id,
                                method
                            );
                            replay = Some(request.clone());
                        }
                        None => {
                            log_info!(
                                "[manager] resume_task {}: started by a {} request whose body is \
                                 no longer available — refusing to resume",
                                task_id,
                                method
                            );
                            self.fail_unresumable_browser_task(
                                task_id,
                                &task,
                                crate::error::POST_ONLY_RESUME_MESSAGE,
                            )
                            .await;
                            return;
                        }
                    }
                }
                Ok(_) => {}
                Err(error) => crate::logger::report_error(
                    "download-manager",
                    "load task request method",
                    &error,
                ),
            }
        }

        // 恢复持久化的浏览器请求上下文：鉴权站点（cookie+token 双因子的 fnOS、
        // 带 Authorization 的私有服务）缺它们 resume 必然 4xx。
        // 旧任务（升级前创建）三者皆空 → 行为与既往完全一致。
        let (resume_cookies, resume_referrer, resume_extra_headers) =
            match crate::task_edit::request_context(&self.db, &task).await {
                Ok(context) => context,
                Err(error) => {
                    let is_bt = is_bt_url(&task.url);
                    self.fail_start(
                        task_id,
                        format!("load request credentials: {error:#}"),
                        &task.queue_id,
                        is_bt,
                    )
                    .await;
                    return;
                }
            };

        // resolver 的 extraHeaders / request 补丁在 run_http_family_task 起跑前应用；
        // 这里的 resume_extra_headers 只来自 DB 中的基础请求上下文。
        // Read actual segment count from DB.  0 means "auto" — the downloader
        // will dynamically calculate the optimal count.
        let seg_count: i32 = self.db.get_task_segments(task_id).await.unwrap_or_default();

        // 域名单连接策略缓存覆盖（同 do_start_task）。
        let seg_count = if seg_count != 1 && is_single_conn_domain(&task.url) {
            log_info!(
                "[manager] resume task {} 域名命中单连接缓存，强制 segments=1",
                task_id
            );
            1
        } else {
            seg_count
        };

        // 轨对任务：从 DB 读回音频轨 URL，重建轨对下载（与 .mpd 后缀正交）。
        let audio_url = if html_only {
            None
        } else {
            self.db.load_audio_url(task_id).await.unwrap_or_default()
        };
        // 插件任务：本次 resolve 的输出是权威值（含"无音轨"）。DB 里的 audio_url
        // 对插件任务只是 sidecar 删除标记（run_track_pair_inner 兜底落库），其
        // ephemeral 直链早已过期，且插件设置可能已改为无音轨模式——绝不回退。
        // 非插件任务（浏览器轨对/重启恢复）照旧读 DB 重建。
        #[cfg(feature = "plugins")]
        let audio_url = if plugin_resolved && !html_only {
            plugin_audio_url
        } else {
            audio_url
        };
        let use_bt = !html_only && is_bt_url(&task.url);
        if use_bt && !self.bt_config.enabled {
            log_warn!(
                "[manager] cannot resume BT task {}: {}",
                task_id,
                BT_DISABLED_MESSAGE
            );
            // 任务若仍停在「排队/下载中/准备中」假象上，落回暂停；已暂停/失败/
            // 完成的任务保持原状。
            self.park_bt_disabled_task(task_id).await;
            return;
        }
        use crate::file_exists::ExistsDecision;
        let decision = if use_bt || html_only {
            ExistsDecision::None
        } else {
            match self.db.get_exists_decision(task_id).await {
                Ok(value) => ExistsDecision::from_db(&value),
                Err(error) => {
                    self.fail_start(
                        task_id,
                        format!("load file-exists decision: {error:#}"),
                        &task.queue_id,
                        use_bt,
                    )
                    .await;
                    return;
                }
            }
        };
        let fresh = if use_bt || self.checksum_preludes.contains_key(task_id) {
            false
        } else if html_only {
            task.downloaded_bytes == 0
        } else {
            match self.never_started(&task).await {
                Ok(fresh) => fresh,
                Err(error) => {
                    self.fail_start(
                        task_id,
                        format!("load resume checkpoint: {error:#}"),
                        &task.queue_id,
                        use_bt,
                    )
                    .await;
                    return;
                }
            }
        };

        #[cfg(feature = "plugins")]
        let resolved = ResolvedSource {
            patch: plugin_patch,
            range_supported: plugin_range_supported,
            ephemeral: plugin_ephemeral,
            total_bytes: plugin_total_bytes,
        };
        #[cfg(not(feature = "plugins"))]
        let resolved = ResolvedSource::default();
        let Some(slot) = self
            .register_run(
                task_id,
                &task.queue_id,
                use_bt,
                task.properties.download_limit_bps,
            )
            .await
        else {
            return;
        };
        let plan = if use_bt {
            #[cfg(feature = "bt")]
            {
                self.prepare_bt_resume(&slot, task).await
            }
            #[cfg(not(feature = "bt"))]
            {
                Err(self.bt_unavailable(&slot, "session_resume").await)
            }
        } else {
            self.prepare_http_resume(
                &slot,
                HttpResume {
                    task,
                    source_url,
                    source_change,
                    request_replaced,
                    resolved,
                    replay,
                    cookies: resume_cookies,
                    referrer: resume_referrer,
                    extra_headers: resume_extra_headers,
                    segments: seg_count,
                    audio_url,
                    decision,
                    fresh,
                },
            )
            .await
        };
        self.launch(slot, plan).await;
    }

    #[cfg(feature = "bt")]
    async fn prepare_bt_resume(
        &mut self,
        slot: &RunSlot,
        task: TaskInfo,
    ) -> Result<LaunchPlan, String> {
        let task_id = slot.task_id.as_str();
        let mut admission = self.bt_admission(task_id).await?;
        let bt_ref = self.open_bt_session(slot, "session_resume").await?;
        // Try to resume from a cached handle (pause→resume within the
        // same app session).  If the handle is found, unpause it and
        // pass it to the download loop so it skips add_torrent entirely.
        // 规则尚未决定时不得复用会话里的句柄：它可能已在写数据。
        let mut existing = if admission.needs_decision() {
            None
        } else {
            match bt_ref.resume_task(task_id).await {
                Ok(h) => h,
                Err(e) => {
                    log_warn!("[manager] BT resume_task error (will re-add): {}", e);
                    None
                }
            }
        };

        // Guard: if the user deleted the download files while the task
        // was paused (within the same app session), the cached handle's
        // in-memory piece bitfield is stale.  Reusing it would produce a
        // corrupt file because librqbit thinks pieces are present when
        // the underlying data is gone.  Detect this by checking whether
        // the output path still exists on disk.  If not, discard the
        // cached handle so that add_torrent runs full re-verification.
        if existing.is_some() && !task.file_name.is_empty() {
            let output_path = PathBuf::from(&task.save_dir).join(&task.file_name);
            // Also check the task-scoped staging directory: a paused
            // download that hasn't finished yet will have its data in
            // save_dir/.bt_stage_<task_id>/ rather than at the final path.
            //
            // The staging check requires actual data, not mere existence:
            // if the user (or an external tool) deleted the staged FILE
            // while the empty directory survived, the cached handle's
            // in-memory piece bitfield would claim pieces that are gone
            // from disk — librqbit would re-create the file sparse, never
            // re-download those pieces, and "complete" a file with
            // zero-filled holes (BUG-BT-PHANTOM-PIECES).
            let stage_path = bt_downloader::bt_stage_dir(&task.save_dir, task_id);
            let output_present =
                output_path.exists() || bt_downloader::stage_dir_has_real_data(&stage_path);
            if !output_present {
                log_info!(
                    "[manager] BT task {} output missing/empty ({} and {}), discarding cached handle for re-verify",
                    task_id,
                    output_path.display(),
                    stage_path.display(),
                );
                // Delete the stale torrent from the session so add_torrent
                // can re-add it fresh with proper piece verification.
                // session.delete also drops the {hash}.bitv fastresume
                // file, so the re-add cannot restore phantom pieces.
                if let Err(error) = bt_ref.delete_task(task_id, false).await {
                    crate::logger::report_error(
                        "download-manager",
                        "discard stale BT handle",
                        &error,
                    );
                    let message = format!("discard stale BT handle: {error:#}");
                    return Err(message);
                }
                existing = None;
            }
        }

        // Build the torrent source for resume: if the task was created
        // from a .torrent file, load the persisted bytes from DB.
        let torrent_source = if is_torrent_file_url(&task.url) {
            let bytes = self
                .db
                .load_torrent_file_bytes(task_id)
                .await
                .unwrap_or_default()
                .unwrap_or_default();
            if bytes.is_empty() {
                log_info!(
                    "[manager] BT task {} has torrent-file:// URL but no persisted bytes!",
                    task_id
                );
                let message = "torrent file bytes lost — cannot resume".to_owned();
                return Err(message);
            }
            TorrentSource::TorrentFileBytes(bytes)
        } else {
            TorrentSource::Magnet(task.url.clone())
        };

        // Load user-specified custom name from DB for BT rename on completion.
        // 存量防护:修复前创建的任务可能把 magnet `dn` 回显误存成了
        // custom_name(见 do_start_task 的 dn_echo 规则)——恢复时同样按
        // 「等于 dn 即非重命名」豁免,避免完成落盘丢真实扩展名。
        let custom_name = {
            let loaded = self
                .db
                .load_bt_custom_name(task_id)
                .await
                .unwrap_or_default();
            let dn_echo = torrent_source.display_name().unwrap_or_default();
            resolve_bt_custom_name(&loaded, &dn_echo)
        };

        let upload_limit_bps = self
            .register_bt_download(&bt_ref, &task)
            .await
            .upload_limit_bps;
        Ok(LaunchPlan::Bt(Box::new(BtPlan {
            session: bt_ref,
            torrent_source: admission.source(torrent_source),
            save_dir: task.save_dir,
            existing_handle: existing,
            admission,
            custom_name,
            upload_limit_bps,
        })))
    }

    async fn prepare_http_resume(
        &mut self,
        slot: &RunSlot,
        facts: HttpResume,
    ) -> Result<LaunchPlan, String> {
        let HttpResume {
            task,
            source_url,
            source_change,
            request_replaced,
            resolved,
            replay,
            cookies,
            referrer,
            extra_headers,
            segments,
            audio_url,
            decision,
            fresh,
        } = facts;
        let task_id = slot.task_id.as_str();
        let html_only = task.html_only;
        let protocol = if html_only || task.record_flv {
            DownloadProtocol::Http
        } else if is_ed2k_url(&task.url) {
            DownloadProtocol::Ed2k
        } else if source_change == SourceChange::File
            && audio_url.is_none()
            && !request_replaced
            && matches!(task_url_protocol(&task.url), Some("http"))
            && self
                .db
                .has_http_download_checkpoint(task_id)
                .await
                .map_err(|error| error.to_string())?
        {
            DownloadProtocol::Http
        } else {
            DownloadProtocol::for_source(&task.url, audio_url.is_some(), task.hls_hint)
        };
        // 保留原 HLS 请求身份和出口，必须在命名、占用临时文件或结算文件大小之前验证新响应。
        let verify_hls_source = !task.record_flv
            && source_change == SourceChange::Hls
            && !html_only
            && !request_replaced
            && audio_url.is_none()
            && matches!(protocol, DownloadProtocol::Http | DownloadProtocol::Hls);
        let protocol = if verify_hls_source {
            DownloadProtocol::Hls
        } else {
            protocol
        };
        let range_verified = self
            .db
            .get_task_range_verified(task_id)
            .await
            .unwrap_or(true);
        let range_verified = range_verified || resolved.range_supported;

        let restart_missing = task.file_clear_state == FileClearState::RestartPending;
        let mut resume_reservation = None;
        let mut hls_http_fallback = false;
        let fresh = if html_only {
            task.downloaded_bytes == 0
        } else if restart_missing {
            true
        } else if let Some(claim) = self.checksum_preludes.get(task_id) {
            if let Err(error) = finish_checksum_claim(claim, false).await {
                return Err(error.to_string());
            }
            if let Some(path) = checksum_temp_path(&task)
                && checksum_partial_owned(claim, &path).await
            {
                resume_reservation = ReservedTempPath::try_new(&self.reserved_temp_paths, path);
                hls_http_fallback = !verify_hls_source
                    && matches!(
                        *claim.lock().unwrap_or_else(|error| error.into_inner()),
                        ChecksumPartial::Retained {
                            hls_http_fallback: true,
                            ..
                        }
                    );
            }
            if resume_reservation.is_none() {
                hls_http_fallback = false;
            }
            resume_reservation.is_none()
        } else {
            fresh
        };
        if !fresh
            && !html_only
            && task.status != 3
            && !task.checksum.is_empty()
            && !self.checksum_preludes.contains_key(task_id)
            && let Some(path) = checksum_temp_path(&task)
        {
            // HTTP fallbacks keep their playlist extension; genuine HLS
            // downloads use a video name and their own checkpoint.
            if !verify_hls_source
                && protocol == DownloadProtocol::Hls
                && crate::url_kind::is_hls_url(&task.file_name)
            {
                match self.db.get_config(&format!("hls_resume_{task_id}")).await {
                    Ok(checkpoint) => hls_http_fallback = checkpoint.is_none(),
                    Err(error) => {
                        return Err(error.to_string());
                    }
                }
            }
            let Some(reservation) = ReservedTempPath::try_new(&self.reserved_temp_paths, path)
            else {
                let message = format!("download partial is reserved: {}", task.file_name);
                return Err(message);
            };
            resume_reservation = Some(reservation);
        }

        // 普通 HTTP 续传已持久化文件大小、分段进度与原始 validator。
        // 已知大小时直接从真实缺口发 Range 请求，避免 HEAD / Range 0-0 /
        // plain GET 重新消耗一次性签名 URL。下游直接发送 Range，并用持久化的
        // ETag / Last-Modified 对 206 响应做版本后验校验。
        //
        // 未知大小仅沿用未验证 hint 任务的免 probe 语义；FTP/HLS/DASH/ED2K
        // 使用各自下载器，不把 HTTP hint 契约扩散到协议专用路径。
        let is_plain_http = hls_http_fallback || protocol == DownloadProtocol::Http;
        // 换源后首次续传必须真实探测新链接：库里的大小属于旧链接，沿用它作 hint
        // 会跳过探测，`settle_source_change` 拿旧值与旧值比较而永远判「未换文件」，
        // 新文件更小时分段越过 EOF 持续 416。换源状态与本次任务行一起读取。
        let source_changed = is_plain_http && source_change != crate::db::SourceChange::Unchanged;
        let resume_hint = if restart_missing || source_changed {
            0
        } else if is_plain_http && task.total_bytes > 0 {
            task.total_bytes
        } else if is_plain_http && !range_verified {
            -1
        } else {
            0
        };
        // ephemeral 直链（一次性/防探测签名 URL）：resolve 刚给出新鲜直链，
        // probe 会作废它 → 跳过 probe（与 start 路径 hint 语义对称）。大小
        // 优先取 resolve 的 total_bytes，其次 DB 已知值，再退 -1（未知但可下）。
        let resume_hint = if resolved.ephemeral {
            if resolved.total_bytes > 0 {
                resolved.total_bytes
            } else if task.total_bytes > 0 {
                task.total_bytes
            } else {
                -1
            }
        } else {
            resume_hint
        };
        // 重放非 GET 请求事务：探测发出的就是那唯一一次提交（单请求探测，响应即数据
        // 连接），库里的大小属于上一次响应，不能当 hint 跳过它。
        let resume_hint = if task.record_flv {
            -1
        } else if replay.is_some() {
            0
        } else {
            resume_hint
        };

        let overwrite = if html_only || task.record_flv || decision == ExistsDecision::Rename {
            crate::file_exists::OverwritePolicy::Never
        } else if matches!(self.file_exists_behavior, FileExistsBehavior::Overwrite) {
            crate::file_exists::OverwritePolicy::Any
        } else if !fresh && decision == crate::file_exists::ExistsDecision::Overwrite {
            crate::file_exists::OverwritePolicy::Only(task.file_name.clone())
        } else {
            crate::file_exists::OverwritePolicy::Never
        };

        // 恢复时优先沿用任务快照里的显式 User-Agent；否则重新解析队列/全局默认值。
        let user_agent = crate::http_request::selected_user_agent(&extra_headers)
            .unwrap_or_default()
            .to_owned();
        // 请求体不落库：非 GET 任务只有在内存仍有请求事务（`replay`）时走到这里，其余已在
        // 体首以 POST_ONLY_RESUME_MESSAGE 失败。重放的事务从 0 重下（截断临时文件、不复用
        // 上一次响应的大小与 validator），理由见 [`ReplayableRequest`]。
        let is_resume = !fresh && replay.is_none();
        let (method, body) = match replay {
            Some(request) => (Some(request.method), request.body),
            None => (None, None),
        };
        Ok(LaunchPlan::Http(Box::new(HttpPlan {
            url: task.url,
            source_url,
            save_dir: task.save_dir,
            file_name: task.file_name,
            segments,
            method,
            body,
            cookies,
            referrer,
            extra_headers,
            user_agent,
            initial_captured_user_agent: false,
            proxy_url: task.proxy_url,
            ignore_tls_errors: task.ignore_tls_errors,
            claim: ClaimPlan {
                reset: fresh && !task.checksum.is_empty(),
                reservation: resume_reservation,
            },
            checksum: task.checksum,
            audio_url,
            hint_file_size: resume_hint,
            range_verified,
            is_resume,
            overwrite,
            protocol,
            html_only,
            record_flv: task.record_flv,
            verify_hls_source,
            hls_http_fallback,
            fresh_download: restart_missing || task.properties.fresh_download,
            prelude: fresh.then_some(if restart_missing {
                StartOrigin::RestartMissing
            } else {
                StartOrigin::Restored
            }),
            resolver_patch: resolved.patch,
        })))
    }
}
