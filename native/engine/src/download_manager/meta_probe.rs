//! 排队与稍后任务的元数据探测。

use super::DownloadManager;
use super::egress::SiteUserAgentRules;
use super::resolve::ProbeSlot;
use super::run_registry::ActiveRun;
use crate::events::EngineEvent;
use crate::http_exchange::ActiveRequestIdentity;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::protocol_proxy::DownloadProtocol;
use crate::proxy_config::ProxyConfig;
use reqwest::Client;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

// HLS 的元数据来自根清单 GET；浏览器 / 插件提示的链接也不能提前消耗。
pub(super) fn defer_meta_probe(protocol: DownloadProtocol, hint_file_size: i64) -> bool {
    protocol == DownloadProtocol::Hls || hint_file_size != 0
}

/// 后台元数据探测的并发上限。批量导入会一次登记上千个探测，不设闸门会同时
/// 发起上千个 HEAD 请求。
pub(super) const META_PROBE_CONCURRENCY: usize = 8;

/// 元数据探测窗口：只对排队前这么多位的任务（以及同时在途不超过这么多的「稍后下载」
/// 任务）发起探测。批量导入上万任务时，其余任务不再各自发 HEAD + Range GET，
/// 名字与大小在下载开始时自然得到。
pub(super) const META_PROBE_WINDOW: usize = 64;

impl DownloadManager {
    /// 测速（[`crate::download_manager::net_probe`]）用的「当前出口」：与任务起跑同一套选择（站点规则 / 协议代理 /
    /// Auto 决策 / 任务级代理），返回 client、出口配置、路由标签与逐跳规则路由器。
    /// 不消费一次性备用链路，不落库、不广播。
    pub(crate) fn probe_egress(
        &self,
        url: &str,
        proxy_url: &str,
        user_agent: &str,
        queue_id: &str,
        ignore_tls_errors: bool,
    ) -> Result<crate::download_manager::net_probe::ProbeEgress, crate::error::DownloadError> {
        let egress = self.task_http_context(
            (url, DownloadProtocol::for_http_family(url, false), None),
            proxy_url,
            user_agent,
            queue_id,
            ignore_tls_errors,
            None,
        )?;
        Ok(crate::download_manager::net_probe::ProbeEgress {
            client: egress.client,
            proxy: egress.proxy,
            route_label: egress.route.to_owned(),
            router: egress.router,
        })
    }

    /// 测速用：按任务 → 队列 → 全局的顺序解析生效的 User-Agent。
    pub(crate) fn probe_user_agent(&self, user_agent: &str, queue_id: &str) -> String {
        self.resolved_task_ua(user_agent, queue_id).to_owned()
    }

    pub(crate) fn probe_site_user_agent_rules(&self, task_id: Option<&str>) -> SiteUserAgentRules {
        task_id
            .and_then(|id| self.probe_active_task(id))
            .map_or(&self.site_user_agent_rules, |entry| {
                &entry.site_user_agent_rules
            })
            .clone()
    }

    pub(crate) fn probe_active_identity(&self, task_id: &str) -> Option<&ActiveRequestIdentity> {
        self.probe_active_task(task_id)?.active_identity.as_deref()
    }

    fn probe_active_task(&self, task_id: &str) -> Option<&ActiveRun> {
        self.runs
            .active(task_id)
            .filter(|entry| !entry.awaiting_decision)
    }

    /// 元数据探测的拦截输入：拦截器、任务信息、只读网络信息。
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn meta_probe_extras(
        &self,
        task_id: &str,
        url: &str,
        file_name: &str,
        save_dir: &str,
        proxy_url: &str,
        ignore_tls_errors: bool,
        user_agent: &str,
        queue_id: &str,
    ) -> (
        Arc<dyn crate::intercept_port::TaskInterceptor>,
        crate::intercept::TaskCtx,
        crate::intercept_port::RunMeta,
    ) {
        let interceptor = self.task_interceptor(task_id, url, url).await;
        let task_ctx = crate::intercept::TaskCtx {
            id: task_id.to_string(),
            url: url.to_string(),
            source_url: url.to_string(),
            file_name: file_name.to_string(),
            save_dir: save_dir.to_string(),
            protocol: crate::intercept::protocol_kind(url, false).as_str(),
            track_pair: false,
            is_resume: false,
        };
        let run_meta = crate::intercept_port::RunMeta {
            proxy_url: proxy_url.to_string(),
            ignore_tls_errors,
            user_agent: self.resolved_task_ua(user_agent, queue_id).to_string(),
        };
        (interceptor, task_ctx, run_meta)
    }

    /// 后台元数据探测（HEAD → GET Range:0-0，非阻塞）：探得文件名/大小后
    /// 更新 DB 并广播 [`EngineEvent::TaskMetaProbed`]；失败静默。
    ///
    /// F020：用任务的鉴权上下文（cookies/referrer/extra_headers）构造 probe
    /// 的 `RequestSpec`，使背景 HEAD probe 与真正下载请求一致，避免鉴权站点
    /// 把缺鉴权的裸 HEAD 重定向到登录页污染 DB 文件名。带 resolver 的任务
    /// 不应调用（探测原始页面 URL 无意义）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_meta_probe(
        &self,
        task_id: String,
        probe_url: String,
        current_name: String,
        probe_spec: crate::request_spec::RequestSpec,
        probe_client: Client,
        probe_proxy: ProxyConfig,
        interceptor: Arc<dyn crate::intercept_port::TaskInterceptor>,
        task_ctx: crate::intercept::TaskCtx,
        run_meta: crate::intercept_port::RunMeta,
    ) {
        let probe_db = self.db.clone();
        let probe_sink = self.sink.clone();
        #[cfg(feature = "plugins")]
        let probe_pm = self.plugin_manager.clone();
        let probe_gate = Arc::clone(&self.probe_gate);
        let slot = ProbeSlot::acquire(&self.probes_outstanding);
        tokio::spawn(async move {
            // 窗口名额随探测结束（含提前返回）释放。
            let _slot = slot;
            // 并发闸门：许可在整个探测期间持有，批量导入的探测按 8 路排队。
            let Ok(_permit) = probe_gate.acquire_owned().await else {
                tracing::debug!("meta probe gate closed before probe started");
                return;
            };
            let mut probe_url = probe_url;
            let mut probe_spec = probe_spec;
            if crate::intercept::wants(
                interceptor.as_ref(),
                crate::intercept_port::InterceptStage::Prepare,
            ) {
                let notes = crate::intercept::ActivityNotes::new(
                    probe_db.clone(),
                    probe_sink.clone(),
                    task_id.clone(),
                );
                let never = CancellationToken::new();
                let kind = crate::intercept::protocol_kind(&probe_url, false);
                let mut target = crate::intercept::RequestTarget {
                    url: &mut probe_url,
                    spec: &mut probe_spec,
                    file_name: None,
                    segment_count: None,
                    connection_cap: None,
                    hint_file_size: None,
                    range_verified: None,
                    is_resume: false,
                    kind,
                    has_audio_track: false,
                };
                match crate::intercept::drive::run_prepare(
                    interceptor.as_ref(),
                    &notes,
                    &never,
                    &task_ctx,
                    &run_meta,
                    0,
                    &mut target,
                )
                .await
                {
                    Err(abort) => {
                        log_warn!("[intercept] task {task_id} meta probe aborted: {abort}");
                        return;
                    }
                    // 一次性凭据：探测会作废它，元数据留待真正下载时获得。
                    Ok(outcome) if outcome.ephemeral => {
                        log_info!(
                            "[intercept] task {task_id} meta probe skipped: plugin declared ephemeral"
                        );
                        return;
                    }
                    Ok(_) => {}
                }
            }
            let probed = crate::meta_prober::probe_task_meta(
                &probe_url,
                &current_name,
                &probe_client,
                &probe_proxy,
                &probe_spec,
            )
            .await;
            let (name, size) = (probed.file_name, probed.total_bytes);
            if !name.is_empty() || size > 0 {
                if !name.is_empty()
                    && let Err(error) = probe_db
                        .update_task_file_name(&task_id, &name, probed.name_inferred)
                        .await
                {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                    return;
                }
                probe_sink.emit(EngineEvent::TaskMetaProbed {
                    task_id: task_id.clone(),
                    file_name: name.clone(),
                    total_bytes: size,
                });
                #[cfg(feature = "plugins")]
                if let Some(pm) = &probe_pm {
                    pm.notify(crate::plugin::PluginEvent::MetaProbed {
                        task_id,
                        url: probe_url,
                        file_name: name,
                        total_bytes: size,
                    })
                    .await;
                }
            }
        });
    }

    /// 剪贴板识别用的只读链接探测（`daemon.link.probe`）：只发一次 HEAD。
    ///
    /// client 与 meta-probe 同源（全局代理 / UA / Auto 路由）；返回的 future 可在 actor 之外
    /// `await`。非 http(s) 链接不联网，直接 `Unknown`。
    pub async fn link_probe_future(
        &self,
        url: String,
    ) -> impl Future<Output = crate::meta_prober::LinkProbe> + Send + use<> {
        self.proxy_config.warm_system_proxy("").await;
        let egress = self.task_http_context(
            (&url, DownloadProtocol::for_http_family(&url, false), None),
            "",
            "",
            "",
            false,
            None,
        );
        let site_request_headers = self.site_request_headers.clone();
        let site_user_agent_rules = self.site_user_agent_rules.clone();
        async move {
            let lower = url.get(..8).unwrap_or(&url).to_ascii_lowercase();
            if let Err(error) = &egress {
                crate::logger::report_warning("download-manager", "link probe egress", error);
            }
            let Some(egress) = (lower.starts_with("http://") || lower.starts_with("https://"))
                .then_some(egress)
                .and_then(Result::ok)
            else {
                return crate::meta_prober::LinkProbe {
                    verdict: crate::meta_prober::LinkVerdict::Unknown,
                    final_url: url,
                    file_name: String::new(),
                    mime: String::new(),
                    total_bytes: 0,
                };
            };
            let mut spec = crate::request_spec::RequestSpec::empty_get();
            spec.egress = egress.router;
            spec.site_request_headers = site_request_headers;
            spec.site_user_agent_rules = site_user_agent_rules;
            crate::meta_prober::probe_link_kind(&url, &egress.client, &spec).await
        }
    }
}
