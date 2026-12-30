//! 起跑与恢复的公共步骤。
//!
//! 两条路径（[`start`]、[`resume`]）各自读取任务事实，产出一份 [`LaunchPlan`]；登记、
//! 限速、认领、出口、请求规格、spawn 与回填 handle 只在这里做一次。登记之后的任何失败
//! 都走 [`DownloadManager::fail_start`]，与 worker 失败产生同一组事件。

use std::sync::{Arc, Mutex};

#[cfg(feature = "bt")]
use futures_util::FutureExt;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use super::{
    ChecksumPartial, DownloadManager, HttpFamilyRun, NewRun, PreludeCtx, ReservedTempPath,
    StartOrigin, TaskDone, TaskEgress, download_failure_reason, persist_task_failure,
    run_http_family_task,
};
#[cfg(feature = "bt")]
use super::{send_task_done, worker_panicked};
#[cfg(feature = "bt")]
use crate::bt_downloader::{BtDownloadParams, SharedBtSession, TorrentSource};
use crate::downloader::outcome::WorkerOutcome;
use crate::file_exists::OverwritePolicy;
use crate::job::DownloadParams;
use crate::job::FrameSource;
use crate::protocol_proxy::DownloadProtocol;
use crate::request_spec::{RequestSpec, SessionCookies};
use crate::speed_limiter::SpeedLimiter;

mod resume;
mod start;

/// 未完成任务的 HLS 会话，以及它所依附的捕获 Cookie。
pub(super) struct RetainedSession {
    captured: String,
    cookies: SessionCookies,
}

impl DownloadManager {
    /// 取本任务的 HLS 会话。捕获的 Cookie 换过（用户修改、插件重新解析）就从空会话开始，
    /// 旧账号的服务器 Cookie 不能盖住新凭据。
    fn retained_session(&mut self, task_id: &str, spec: &RequestSpec) -> SessionCookies {
        let captured = spec
            .extra_headers
            .iter()
            .find_map(|(name, value)| name.eq_ignore_ascii_case("cookie").then_some(value))
            .unwrap_or(&spec.cookies);
        if let Some(kept) = self.hls_sessions.get(task_id)
            && kept.captured == *captured
        {
            return kept.cookies.clone();
        }
        let cookies = SessionCookies::default();
        self.hls_sessions.insert(
            task_id.to_owned(),
            RetainedSession {
                captured: captured.clone(),
                cookies: cookies.clone(),
            },
        );
        cookies
    }
}

/// 一轮已登记、已认领（库里为「准备中」）的运行。
struct RunSlot {
    task_id: String,
    queue_id: String,
    is_bt: bool,
    generation: u64,
    token: CancellationToken,
    speed_limiter: SpeedLimiter,
}

enum LaunchPlan {
    Http(Box<HttpPlan>),
    #[cfg(feature = "bt")]
    Bt(Box<BtPlan>),
}

/// 非 BT 任务的起跑输入。
struct HttpPlan {
    /// 实际下载地址（插件解析后的）。
    url: String,
    /// 任务持久化的原始地址，早于 resolver 改写。
    source_url: String,
    save_dir: String,
    file_name: String,
    segments: i32,
    method: Option<String>,
    body: Option<crate::request_spec::CapturedRequestBody>,
    cookies: String,
    referrer: String,
    extra_headers: std::collections::HashMap<String, String>,
    /// 任务级显式 UA；空 = 用队列 / 全局默认值。
    user_agent: String,
    initial_captured_user_agent: bool,
    proxy_url: String,
    ignore_tls_errors: bool,
    checksum: String,
    audio_url: Option<String>,
    hint_file_size: i64,
    range_verified: bool,
    is_resume: bool,
    overwrite: OverwritePolicy,
    protocol: DownloadProtocol,
    html_only: bool,
    record_flv: bool,
    verify_hls_source: bool,
    hls_http_fallback: bool,
    fresh_download: bool,
    /// `Some` = 从未起跑过，先跑启动序幕。
    prelude: Option<StartOrigin>,
    claim: ClaimPlan,
    resolver_patch: Option<(String, crate::intercept::RequestPatch)>,
}

/// 校验和任务对临时文件的认领如何进入本次运行。
struct ClaimPlan {
    /// 丢弃上一轮留下的认领。
    reset: bool,
    /// 续传已预订到的临时文件。
    reservation: Option<ReservedTempPath>,
}

#[cfg(feature = "bt")]
struct BtPlan {
    session: Arc<SharedBtSession>,
    torrent_source: TorrentSource,
    save_dir: String,
    existing_handle: Option<crate::bt_types::BtHandle>,
    /// 已确认的文件选择，或仍待规则决定的回执。
    admission: super::bt_rules::Admission,
    custom_name: String,
    upload_limit_bps: u64,
}

impl DownloadManager {
    /// 起跑失败：落失败态并产生一次结束回执，与 worker 失败走同一收尾（自动重试、`onError`、
    /// `task.failed`、空出槽位）。还没登记就失败的先补一条占位登记，回执才有世代可对。
    pub(super) async fn fail_start(
        &mut self,
        task_id: &str,
        message: String,
        queue_id: &str,
        is_bt: bool,
    ) {
        let registered = self.runs.active(task_id).map(|run| run.generation);
        let generation = match registered {
            Some(generation) => Some(generation),
            None => {
                self.begin_run(
                    task_id,
                    NewRun {
                        token: CancellationToken::new(),
                        is_bt,
                        queue_id: queue_id.to_owned(),
                        site_user_agent_rules: None,
                    },
                )
                .await
            }
        };
        let Some(generation) = generation else {
            persist_task_failure(task_id, message, &self.db, &self.progress_tx).await;
            return;
        };
        self.receipts.push(TaskDone::finished(
            task_id.to_owned(),
            generation,
            WorkerOutcome::failed(message),
        ));
    }

    /// 起跑前把状态认领为「准备中」：worker 之后只在任务仍处于运行态时才写运行阶段
    /// （见 [`crate::db::Db::enter_run_phase`]），从暂停 / 失败恢复的任务必须先离开旧状态。
    ///
    /// 认领后立刻广播。worker 要先联网探测才报进度，这期间线路等事件会让客户端按手上的任务行
    /// 重新发布；还停在「失败」的行会被当成最终结果，自动重试时误报一次下载失败。
    pub(super) async fn claim_run(&mut self, task_id: &str, queue_id: &str, is_bt: bool) -> bool {
        let Err(error) = self.db.update_task_status(task_id, 5, "").await else {
            self.forget_startup_resume(task_id).await;
            self.emit_progress_from_db(task_id, 5, 0, "", 0).await;
            return true;
        };
        let message = format!("claim task for download: {error:#}");
        self.fail_start(task_id, message, queue_id, is_bt).await;
        false
    }

    /// 登记一轮运行并认领任务。登记先于任何可能重入的步骤，容量与队列判断才准确；
    /// worker 在 spawn 之后回填。
    async fn register_run(
        &mut self,
        task_id: &str,
        queue_id: &str,
        is_bt: bool,
        download_limit_bps: i64,
    ) -> Option<RunSlot> {
        let token = CancellationToken::new();
        let generation = self
            .begin_run(
                task_id,
                NewRun {
                    token: token.clone(),
                    is_bt,
                    queue_id: queue_id.to_owned(),
                    site_user_agent_rules: None,
                },
            )
            .await?;
        let speed_limiter = self.limiter_for_task(task_id, queue_id, download_limit_bps);
        self.claim_run(task_id, queue_id, is_bt)
            .await
            .then(|| RunSlot {
                task_id: task_id.to_owned(),
                queue_id: queue_id.to_owned(),
                is_bt,
                generation,
                token,
                speed_limiter,
            })
    }

    /// 按计划 spawn worker；准备或起跑失败时恰好产生一次结束回执。
    async fn launch(&mut self, slot: RunSlot, plan: Result<LaunchPlan, String>) {
        let spawned = match plan {
            Ok(LaunchPlan::Http(plan)) => self.spawn_http(&slot, *plan).await,
            #[cfg(feature = "bt")]
            Ok(LaunchPlan::Bt(plan)) => Ok((self.spawn_bt(&slot, *plan), None)),
            Err(message) => Err(message),
        };
        match spawned {
            Ok((handle, recording)) => {
                self.runs
                    .attach(&slot.task_id, slot.generation, handle, recording);
            }
            Err(message) => {
                self.fail_start(&slot.task_id, message, &slot.queue_id, slot.is_bt)
                    .await;
            }
        }
    }

    async fn spawn_http(
        &mut self,
        slot: &RunSlot,
        plan: HttpPlan,
    ) -> Result<(JoinHandle<()>, Option<crate::recording::Control>), String> {
        let task_id = slot.task_id.as_str();
        // 一次性备用链路（Auto）与解析钉定的出口在此消费，站点规则 / Auto 决策 / 专属
        // client 的取舍只有这一份实现。
        let (route_subject, forced_route, overrides, site_user_agent_rules) =
            self.take_start_route(task_id);
        self.proxy_config.warm_system_proxy(&plan.proxy_url).await;
        let TaskEgress {
            client,
            proxy,
            route,
            auto_ctx,
            router,
            pac: pac_routing,
        } = self
            .task_http_context(
                (
                    route_subject.as_deref().unwrap_or(&plan.url),
                    plan.protocol,
                    overrides.as_deref(),
                ),
                &plan.proxy_url,
                &plan.user_agent,
                &slot.queue_id,
                plan.ignore_tls_errors,
                forced_route,
            )
            .map_err(|error| crate::error::download_error_chain_text(&error))?;
        self.publish_task_route(task_id, route, &proxy.log_endpoint())
            .await;

        // 完整 HTTP 请求事务：method/body 来自浏览器扩展，用于一比一重建 form-POST 等
        // 非 GET 触发的下载。见 downloader.rs 的 RequestSpec / build_request。
        let mut spec = crate::request_spec::RequestSpec::from_captured(
            plan.method.as_deref(),
            plan.cookies.clone(),
            plan.referrer.clone(),
            plan.extra_headers.clone(),
            plan.body,
        );
        spec.egress = router;
        spec.retained_session = Some(self.retained_session(task_id, &spec));
        spec.site_request_headers = self.site_request_headers.clone();
        spec.explicit_user_agent = !plan.user_agent.trim().is_empty();
        spec.initial_captured_user_agent = plan.initial_captured_user_agent;
        if spec.initial_captured_user_agent {
            spec.initial_capture_fallback_ua =
                Some(self.resolved_task_ua("", &slot.queue_id).to_owned());
        }
        if !spec.explicit_user_agent {
            spec.site_user_agent_rules = site_user_agent_rules;
        }
        if let Some(run) = self.runs.active_mut(task_id) {
            run.site_user_agent_rules = spec.site_user_agent_rules.clone();
        }

        // 多 CDN / 多网卡输入与主请求使用同一份 UA。
        let user_agent = self
            .resolved_task_ua(&plan.user_agent, &slot.queue_id)
            .to_string();
        let cdn = self.cdn_task_input(plan.ignore_tls_errors, &proxy, &user_agent);
        // 插件解析出的直链常绑定解析时的出口 IP：多网卡聚合会换公网 IP，不启用。
        let multi_nic = if route_subject.is_some() {
            None
        } else {
            self.multi_nic_input(
                plan.ignore_tls_errors,
                &proxy,
                auto_ctx
                    .as_ref()
                    .is_some_and(|ctx| !ctx.alternates.is_empty()),
                &user_agent,
            )
        };
        // 对端连接不经代理：可能走代理的任务整个不用（站点规则还会让重定向后的某一跳
        // 走代理），否则会暴露用户要隐藏的地址。插件解析出的地址带有账号或时效信息，
        // 同样不用。关闭了证书校验的下载无法确认源站身份，也不用。
        let peer_source = self.peer_source.clone().filter(|_| {
            route_subject.is_none()
                && !plan.ignore_tls_errors
                && auto_ctx.is_none()
                && !proxy.is_active()
                && spec.egress.is_none()
        });
        let unattended = self.db.is_task_unattended(task_id).await.unwrap_or(false);
        let interceptor = if plan.html_only {
            crate::intercept::noop()
        } else {
            self.task_interceptor(task_id, &plan.source_url, &plan.url)
                .await
        };
        // 只有 HLS / DASH（含轨对）的 mux 用得到 ffmpeg，其余协议不必在 actor 上为每个任务
        // 读一次配置、stat 并扫描 PATH。
        let ffmpeg_path = if matches!(
            plan.protocol,
            DownloadProtocol::Hls | DownloadProtocol::Dash
        ) {
            crate::components::resolve_ffmpeg(&self.db, &self.data_dir).await
        } else {
            None
        };
        let params = DownloadParams {
            task_id: slot.task_id.clone(),
            url: plan.url,
            save_dir: plan.save_dir,
            file_name: plan.file_name,
            segment_count: plan.segments,
            is_resume: plan.is_resume,
            range_verified: plan.range_verified,
            db: self.db.clone(),
            client,
            progress_tx: self.progress_tx.bound(FrameSource::Run(slot.generation)),
            cancel_token: slot.token.clone(),
            speed_limiter: slot.speed_limiter.clone(),
            cookies: plan.cookies,
            referrer: plan.referrer,
            hint_file_size: plan.hint_file_size,
            proxy_config: proxy,
            sink: self.sink.clone(),
            selector: self.selector.clone(),
            checksum: plan.checksum,
            extra_headers: plan.extra_headers,
            spec,
            audio_url: plan.audio_url,
            auto_max_connections: self.auto_max_connections,
            use_server_time: self.use_server_time,
            overwrite: plan.overwrite,
            // 段行布局属主令牌：多段路径起飞时落 tasks.segments_epoch，旧 spawn 迟到的
            // 段进度写全类失效。
            spawn_gen: slot.generation as i64,
            ffmpeg_path,
            cdn,
            auto_proxy: auto_ctx,
            multi_nic,
            peer_source,
            unattended,
            preprobed: None,
            interceptor,
            connection_cap: 0,
            run_meta: crate::intercept_port::RunMeta {
                proxy_url: plan.proxy_url,
                ignore_tls_errors: plan.ignore_tls_errors,
                user_agent,
            },
        };
        let active_identity = if matches!(
            plan.protocol,
            DownloadProtocol::Ftp | DownloadProtocol::Ed2k
        ) {
            None
        } else {
            self.track_active_identity(&params)
        };

        if plan.claim.reset {
            self.checksum_preludes.remove(task_id);
        }
        let checksum_prelude = if params.checksum.is_empty() {
            None
        } else {
            let claim = self
                .checksum_preludes
                .entry(slot.task_id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(ChecksumPartial::Unclaimed)));
            if let Some(reservation) = plan.claim.reservation {
                *claim.lock().unwrap_or_else(|error| error.into_inner()) =
                    ChecksumPartial::Reserved {
                        reservation,
                        hls_http_fallback: plan.hls_http_fallback,
                    };
            }
            Some(Arc::clone(claim))
        };
        let recording = (plan.record_flv
            || matches!(
                plan.protocol,
                DownloadProtocol::Hls | DownloadProtocol::Dash
            ) && !plan.hls_http_fallback)
            .then(|| crate::recording::Control::new(task_id));
        let run = HttpFamilyRun {
            params,
            active_identity,
            protocol: plan.protocol,
            verify_hls_source: plan.verify_hls_source,
            recording: recording.clone(),
            html_only: plan.html_only,
            record_flv: plan.record_flv,
            fresh_download: plan.fresh_download,
            // 命名、dedup 与预订都在 worker 序幕里执行：probe 是网络 IO，不得占住 actor。
            prelude: plan.prelude.map(|origin| PreludeCtx {
                global: self.file_exists_behavior,
                protocol: plan.protocol,
                dedup_only: plan.html_only || plan.record_flv,
                origin,
            }),
            reserved_set: Arc::clone(&self.reserved_temp_paths),
            checksum_prelude,
            hls_http_fallback: plan.hls_http_fallback,
            done_tx: self.done_tx.clone(),
            spawn_gen: slot.generation,
            resolver_patch: plan.resolver_patch,
            pac_routing,
        };
        let span = tracing::error_span!("download_task", task_id = %slot.task_id);
        let handle = tokio::spawn(run_http_family_task(run).instrument(span));
        Ok((handle, recording))
    }

    /// 确保 BT 会话可用。BT 不走 HTTP 出口决策，解析留下的出口一并作废。
    async fn ready_bt_session(&mut self, slot: &RunSlot, stage: &str) -> Result<(), String> {
        #[cfg(feature = "plugins")]
        self.resolved_egress.remove(&slot.task_id);
        self.ensure_bt_session().await.map_err(|error| {
            let message = error.to_string();
            tracing::error!(
                task_id = %slot.task_id,
                generation = slot.generation,
                protocol = "bt",
                stage,
                reason = %download_failure_reason(&message),
                "download failed"
            );
            message
        })
    }

    /// 无 BT 后端：会话不可能就绪，返回应上报的原因。
    #[cfg(not(feature = "bt"))]
    async fn bt_unavailable(&mut self, slot: &RunSlot, stage: &str) -> String {
        match self.ready_bt_session(slot, stage).await {
            Ok(()) => "BT session unavailable".to_owned(),
            Err(message) => message,
        }
    }

    #[cfg(feature = "bt")]
    async fn open_bt_session(
        &mut self,
        slot: &RunSlot,
        stage: &str,
    ) -> Result<Arc<SharedBtSession>, String> {
        self.ready_bt_session(slot, stage).await?;
        // BT 出口由会话级代理决定：落「链路」标签并记日志。
        self.publish_task_route(
            &slot.task_id,
            self.bt_session_route.0,
            &self.bt_session_route.1,
        )
        .await;
        self.bt_session.clone().ok_or_else(|| {
            crate::log_error!(
                "[manager] BUG: bt_session is None after ensure_bt_session succeeded"
            );
            "BT session unavailable".to_owned()
        })
    }

    #[cfg(feature = "bt")]
    fn spawn_bt(&mut self, slot: &RunSlot, plan: BtPlan) -> JoinHandle<()> {
        let mut admission = plan.admission;
        let params = BtDownloadParams {
            task_id: slot.task_id.clone(),
            torrent_source: plan.torrent_source,
            save_dir: plan.save_dir,
            db: self.db.clone(),
            progress_tx: self.progress_tx.bound(FrameSource::Run(slot.generation)),
            cancel_token: slot.token.clone(),
            session: plan.session.session(),
            bt_runtime: plan.session.runtime_handle(),
            shared_bt: plan.session,
            existing_handle: plan.existing_handle,
            pre_selected_indices: std::mem::take(&mut admission.indices),
            skip_file_selection: admission.all,
            custom_name: plan.custom_name,
            selector: self.selector.clone(),
            sink: self.sink.clone(),
            upload_limit_bps: plan.upload_limit_bps,
        };
        let (task_id, generation) = (slot.task_id.clone(), slot.generation);
        let selection_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.bt_selection_ready
            .insert(task_id.clone(), (generation, Arc::clone(&selection_ready)));
        let done_tx = self.done_tx.clone();
        // 上一次完成的清理会删 staging，不能与新一轮重叠。登记留着：这一轮可能没等到就被取消，
        // 下一轮仍要等。
        let cleanup = self.after_commits.get(&slot.task_id).cloned();
        let stage_gate = self.stage_gate.clone();
        let cancel = slot.token.clone();
        let span = tracing::error_span!("download_task", task_id = %slot.task_id);
        tokio::spawn(
            async move {
                // 启动清理也可能正在删这个任务的空暂存目录：都等删完再写。网络盘可能一直不返回，
                // 等待期间仍要响应暂停与停机。
                let staging_free = async {
                    if let Some(cleanup) = cleanup {
                        cleanup.cancelled().await;
                    }
                    stage_gate.released(&task_id).await;
                };
                let ready = tokio::select! {
                    biased;
                    () = staging_free => true,
                    () = cancel.cancelled() => false,
                };
                if !ready {
                    let outcome = WorkerOutcome::Cancelled;
                    send_task_done(&done_tx, TaskDone::finished(task_id, generation, outcome))
                        .await;
                    return;
                }
                let run = std::panic::AssertUnwindSafe(super::bt_rules::run(
                    params,
                    admission,
                    &done_tx,
                    generation,
                    selection_ready,
                ));
                let outcome = match run.catch_unwind().await {
                    Ok(Ok(done)) => WorkerOutcome::Completed(done),
                    Ok(Err(error)) => {
                        let outcome = WorkerOutcome::from_error(&error);
                        if matches!(outcome, WorkerOutcome::Failed(_)) {
                            crate::logger::report_error("BT", "run download worker", &error);
                        }
                        outcome
                    }
                    Err(panic_info) => worker_panicked(&task_id, &panic_info),
                };
                send_task_done(&done_tx, TaskDone::finished(task_id, generation, outcome)).await;
            }
            .instrument(span),
        )
    }
}
