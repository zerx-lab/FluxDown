//! 首次起跑：从排队项产出 [`LaunchPlan`]。

use futures_util::future::BoxFuture;

#[cfg(feature = "bt")]
use super::{BtPlan, RunSlot};
use super::{ClaimPlan, HttpPlan, LaunchPlan};
#[cfg(feature = "bt")]
use crate::bt_downloader::TorrentSource;
#[cfg(feature = "bt")]
use crate::download_manager::resolve_bt_custom_name;
use crate::download_manager::{
    DownloadManager, QueuedTask, StartOrigin, is_bt_url, is_ed2k_url, is_magnet,
    is_torrent_file_url,
};
use crate::logger::log_info;
use crate::protocol_proxy::DownloadProtocol;
use crate::segment_coordinator::is_single_conn_domain;

impl DownloadManager {
    /// Internal: actually spawn the download task (no concurrency check).
    ///
    /// 返回擦除类型的 future：起跑路径嵌套很深，宿主 spawn 整个事件循环时，编译器推导
    /// `Send` 会超过递归上限。
    pub(in crate::download_manager) fn do_start_task(
        &mut self,
        queued: QueuedTask,
    ) -> BoxFuture<'_, ()> {
        Box::pin(self.start_run(queued))
    }

    async fn start_run(&mut self, queued: QueuedTask) {
        #[cfg(feature = "bt")]
        if self.bt_rebuild.is_some() && queued.is_bt() {
            // 由普通链接解析成 BT 的任务还占着解析时的登记：不放掉，排队项会被当成已在运行而丢弃。
            if self.runs.release(&queued.task_id).is_some() {
                if let Err(error) = self.db.update_task_status(&queued.task_id, 0, "").await {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                }
                self.emit_progress_from_db(&queued.task_id, 0, 0, "", 0)
                    .await;
            }
            // 排队期间暂停再继续走的是恢复路径，只认库里的名字。
            if queued.torrent_file_bytes.is_empty()
                && let Err(error) = self
                    .save_requested_bt_name(
                        &queued.task_id,
                        &TorrentSource::Magnet(queued.url.clone()),
                        &queued.file_name,
                    )
                    .await
            {
                crate::logger::report_error("download-manager", "persist BT custom name", &error);
            }
            // 会话就绪后启动。
            self.queue.pending.push_back(queued);
            self.broadcast_queue_positions();
            return;
        }
        let task_properties =
            match crate::task_edit::load_properties(&self.db, &queued.task_id).await {
                Ok(properties) => properties,
                Err(error) => {
                    let is_bt = is_bt_url(&queued.url);
                    self.fail_start(
                        &queued.task_id,
                        format!("load task properties: {error:#}"),
                        &queued.queue_id,
                        is_bt,
                    )
                    .await;
                    return;
                }
            };
        // 插件惰性解析守卫（体首）：命中 resolver 且未解析 → off-actor resolve 后再入。
        #[cfg(feature = "plugins")]
        let mut queued = queued;
        // 解析交给起跑的出口只属于紧随其后的这次再入（已解析且仍绑定插件）；其余起跑一律作废，
        // 防止插件被卸载 / 忽略插件重试后的直连起跑沿用旧钉定。
        #[cfg(feature = "plugins")]
        if !queued.resolved || queued.resolver_plugin_id.is_empty() {
            self.resolved_egress.remove(&queued.task_id);
        }
        #[cfg(feature = "plugins")]
        if !queued.resolved
            && (!queued.resolver_plugin_id.is_empty() || !queued.resolver_item.is_empty())
        {
            // 绑定以 DB 为准（与 do_resume_task 对称）：排队期间插件被卸载会清掉 DB 绑定，
            // 内存里的 QueuedTask 仍带着失效的 resolver。读库失败按「仍绑定」处理。
            let second_stage = !queued.resolver_item.is_empty();
            match self.db.get_task_resolver(&queued.task_id).await {
                Ok(bound) if bound.is_empty() => {
                    queued.resolver_plugin_id.clear();
                    if second_stage {
                        // 二段解析任务的链接是分享页，绝不按原始链接下载：重新绑定，
                        // 仍无可用插件则 fail-closed。
                        match self.rebind_second_stage(&queued.task_id).await {
                            Some(identity) => {
                                queued.resolver_plugin_id = identity;
                                self.begin_resolve_start(queued).await;
                            }
                            None => self.fail_second_stage_unavailable(&queued.task_id).await,
                        }
                        return;
                    }
                }
                Ok(bound) => {
                    if queued.resolver_plugin_id.is_empty() {
                        queued.resolver_plugin_id = bound;
                    }
                    self.begin_resolve_start(queued).await;
                    return;
                }
                Err(error) => {
                    crate::logger::report_error(
                        "download-manager",
                        "load task resolver for start guard",
                        &error,
                    );
                    if queued.resolver_plugin_id.is_empty() {
                        self.fail_second_stage_unavailable(&queued.task_id).await;
                    } else {
                        self.begin_resolve_start(queued).await;
                    }
                    return;
                }
            }
        }
        let QueuedTask {
            task_id,
            url,
            save_dir,
            file_name,
            segments,
            is_resume: _,
            cookies,
            referrer,
            hint_file_size,
            hls_hint,
            record_flv,
            torrent_file_bytes,
            proxy_url,
            user_agent,
            initial_captured_user_agent,
            queue_id,
            checksum,
            ignore_tls_errors,
            extra_headers,
            #[cfg(feature = "bt")]
            selected_file_indices,
            #[cfg(not(feature = "bt"))]
                selected_file_indices: _,
            method,
            body,
            audio_url,
            resolver_plugin_id: _,
            resolved: _,
            range_supported,
            resolver_item: _,
            source_url,
            resolver_patch,
        } = queued;

        // Four-tier segment count priority:
        //   1. Task-level explicit choice (segments > 0) — highest priority
        //   2. Queue default_segments (> 0) — inherits from queue when task is auto
        //   3. Global default_segments (> 0) — global setting from config
        //   4. Segment advisor (segments == 0) — dynamic calculation at runtime
        let queue_default = self
            .queue
            .settings
            .get(&queue_id)
            .map(|q| q.default_segments)
            .filter(|&s| s > 0)
            .unwrap_or(0);
        let segments = if segments > 0 {
            segments
        } else if queue_default > 0 {
            queue_default
        } else if self.global_default_segments > 0 {
            self.global_default_segments
        } else {
            0 // 0 → segment_advisor will calculate
        };

        // 第 5 层：域名单连接策略缓存覆盖。
        // 如果此域名曾因多连接被服务器拒绝（403/429），自动降级为单线程，
        // 避免重蹈覆辙。缓存带 24h TTL，过期后重新尝试多线程。
        let segments = if segments != 1 && is_single_conn_domain(&url) {
            log_info!(
                "[manager] task {} 域名命中单连接缓存，强制 segments=1",
                task_id
            );
            1
        } else {
            segments
        };

        // 通知平面：onStart（fire-and-forget，用解析后的实际 url）。
        #[cfg(feature = "plugins")]
        if let Some(pm) = &self.plugin_manager {
            pm.notify(crate::plugin::PluginEvent::Start {
                task_id: task_id.clone(),
                url: url.clone(),
            })
            .await;
        }

        // 队列 `queue.started` 必须先于该队列的首个 `task.started`：这里先登记占用
        // （空闲 → 占用的边沿在此触发），随后 `sync_queue_occupancy` 看到的就是
        // 已登记状态，不会重复通知。
        self.mark_queue_occupied(&queue_id);

        // Webhook：task.started（与 onStart 同点位，`do_start_task` 只走首次
        // 启动，resume 由 `do_resume_task` 承接，因此语义就是「首次进入
        // downloading」）。
        let started_event = self.webhook_task_event(
            crate::model::WebhookEventKind::TaskStarted,
            crate::model::WebhookTask {
                id: task_id.clone(),
                file_name: file_name.clone(),
                url: url.clone(),
                save_dir: save_dir.clone(),
                total_bytes: hint_file_size,
                status: 1,
                error_message: String::new(),
            },
            &queue_id,
        );
        self.emit_task_event(started_event);

        let use_bt = is_magnet(&url) || !torrent_file_bytes.is_empty() || is_torrent_file_url(&url);
        let Some(slot) = self
            .register_run(
                &task_id,
                &queue_id,
                use_bt,
                task_properties.download_limit_bps,
            )
            .await
        else {
            return;
        };
        let plan = if use_bt {
            #[cfg(feature = "bt")]
            {
                let source = if torrent_file_bytes.is_empty() {
                    TorrentSource::Magnet(url)
                } else {
                    TorrentSource::TorrentFileBytes(torrent_file_bytes)
                };
                self.prepare_bt_start(&slot, source, save_dir, &file_name, selected_file_indices)
                    .await
            }
            #[cfg(not(feature = "bt"))]
            {
                Err(self.bt_unavailable(&slot, "session_start").await)
            }
        } else {
            let protocol = if record_flv {
                DownloadProtocol::Http
            } else if is_ed2k_url(&url) {
                DownloadProtocol::Ed2k
            } else {
                DownloadProtocol::for_source(&url, audio_url.is_some(), hls_hint)
            };
            Ok(LaunchPlan::Http(Box::new(HttpPlan {
                url,
                source_url,
                save_dir,
                file_name,
                segments,
                method,
                body,
                cookies,
                referrer,
                extra_headers,
                user_agent,
                initial_captured_user_agent,
                proxy_url,
                ignore_tls_errors,
                claim: ClaimPlan {
                    reset: checksum.is_empty(),
                    reservation: None,
                },
                checksum,
                audio_url,
                hint_file_size,
                // hint 任务（插件 ephemeral / 浏览器扩展 fileSize）默认 Range 未
                // 验证 → 保守单流启动；resolver 插件显式担保（rangeSupported）
                // 时按已验证多段起飞。非 hint 任务照常 probe，此值不参与判定。
                range_verified: hint_file_size == 0 || range_supported,
                is_resume: false,
                overwrite: if record_flv {
                    crate::file_exists::OverwritePolicy::Never
                } else {
                    self.global_overwrite_policy()
                },
                protocol,
                html_only: false,
                record_flv,
                verify_hls_source: false,
                hls_http_fallback: false,
                fresh_download: task_properties.fresh_download,
                prelude: Some(StartOrigin::New),
                resolver_patch,
            })))
        };
        self.launch(slot, plan).await;
    }

    /// 判定并保存用户给磁力任务起的名字，返回空串表示不改名。
    #[cfg(feature = "bt")]
    async fn save_requested_bt_name(
        &self,
        task_id: &str,
        source: &TorrentSource,
        file_name: &str,
    ) -> Result<String, crate::error::DbError> {
        // Validate and persist user-specified custom name for BT rename.
        //
        // Only treat file_name as a custom rename target when the task
        // comes from a magnet URL and the user explicitly typed a name.
        // For .torrent-file tasks the file_name is auto-derived from the
        // .torrent filename (without the ".torrent" extension) by the client
        // layer — it has no extension and does not represent the user's
        // intent to rename the download.  Using it as custom_name would
        // cause the completed file to be saved without its real extension
        // (e.g. "cachyos-desktop-linux-260308" instead of
        // "cachyos-desktop-linux-260308.iso").
        //
        // The same trap exists for magnet tasks: the magnet `dn` display
        // name (usually extension-less, e.g. "Sintel") flows back as
        // file_name from every entry point that pre-fills it (browser
        // extension NMH `filename=`, the new-task dialog prefill), and it
        // is NOT a rename request — qBittorrent treats `dn` purely as a
        // cosmetic placeholder until metadata arrives, never as the disk
        // name.  So a file_name that merely echoes `dn` is ignored; only
        // a name that differs from `dn` proves user intent.
        //
        // Rule: custom_name is only honoured for magnet-URL tasks where
        // file_name is non-empty, safe, and differs from the magnet `dn`.
        // Torrent-file tasks always discover their real name from
        // metadata and never rename.
        let dn_echo = source.display_name().unwrap_or_default();
        let custom_name = if matches!(source, TorrentSource::TorrentFileBytes(_)) {
            // Task created from a .torrent file — ignore file_name.
            String::new()
        } else {
            resolve_bt_custom_name(file_name, &dn_echo)
        };

        if !custom_name.is_empty() {
            self.db.save_bt_custom_name(task_id, &custom_name).await?;
        }
        Ok(custom_name)
    }

    #[cfg(feature = "bt")]
    async fn prepare_bt_start(
        &mut self,
        slot: &RunSlot,
        torrent_source: TorrentSource,
        save_dir: String,
        file_name: &str,
        selected_file_indices: Vec<i32>,
    ) -> Result<LaunchPlan, String> {
        let task_id = slot.task_id.as_str();
        // 会话建不起来时，用户重试走的是恢复路径，只认库里的名字：先保存再开会话。
        let custom_name = self
            .save_requested_bt_name(task_id, &torrent_source, file_name)
            .await
            .map_err(|error| format!("persist BT custom name: {error}"))?;
        let mut admission = self.bt_admission(task_id).await?;
        let session = self.open_bt_session(slot, "session_start").await?;
        if admission.indices.is_empty() {
            admission.indices = selected_file_indices;
        }
        // 任务级选项按库登记（选片方式、两个方向的限速、文件优先级）；行刚插入时通常都是
        // 缺省值，恢复路径会带上用户后来设置的值。
        let upload_limit_bps = match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) => {
                self.register_bt_download(&session, &task)
                    .await
                    .upload_limit_bps
            }
            _ => 0,
        };
        Ok(LaunchPlan::Bt(Box::new(BtPlan {
            session,
            torrent_source: admission.source(torrent_source),
            save_dir,
            existing_handle: None,
            admission,
            custom_name,
            upload_limit_bps,
        })))
    }
}
