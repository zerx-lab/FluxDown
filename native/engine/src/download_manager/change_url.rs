//! 更换下载地址。

use super::DownloadManager;
use super::ForcedRoute;
use super::create::task_url_protocol;
use super::egress::TaskEgress;
use super::is_bt_url;
use super::normalize_task_url_scheme;
use crate::logger::log_info;
use crate::protocol_proxy::DownloadProtocol;
use crate::protocol_proxy::ProtocolProxies;
use crate::proxy_config::ProxyConfig;
use crate::proxy_config::ProxyMode;
use std::sync::Arc;

/// Stored credentials cannot move to another request origin.
pub const CHANGE_URL_CREDENTIAL_ORIGIN_ERROR: &str = "credential-origin-mismatch";

/// The saved transfer plan cannot be resumed with this source.
pub const CHANGE_URL_CHECKPOINT_ERROR: &str = "checkpoint-unsupported";

/// 浏览器接管的非 GET 请求事务（方法 + 请求体），只存本进程内存：请求体常带凭据
/// （OneDrive 打包下载的 `pacToken`），不落库。同一引擎生命周期内的自动重试 / 手动
/// 恢复据此原样重放整个事务并从 0 重下——服务端按原 method 逐跳重定向（301 / 302 /
/// 303 改 GET、307 / 308 保持），每次重放的跳转终点与响应体都可能不同（重新生成的
/// 打包、换发的签名直链），已下字节没有可靠的拼接依据。引擎重启后条目不在，恢复照旧
/// 以 [`crate::error::POST_ONLY_RESUME_MESSAGE`] 失败。
#[derive(Clone)]
pub(super) struct ReplayableRequest {
    /// 与 `tasks.request_method` 同一规范化值（见 `crate::request_spec::persisted_request_method`）。
    pub(super) method: String,
    pub(super) body: Option<crate::request_spec::CapturedRequestBody>,
}

impl DownloadManager {
    /// 为当前任务解析代理/UA/TLS 策略并构建一致的 HTTP 上下文。
    ///
    /// 站点代理规则只对「跟随全局」（`proxy_url` 为空）的任务生效：链接命中规则时任务
    /// 出口取该规则；未命中时取全局模式（含 Auto 决策）。插件解析过的任务传**源链接**
    /// （页面 URL）：解析产物视同一次重定向，最终链接由 `rule_route::apply` 重匹配——命中
    /// 他条规则才改道，未命中沿用源链接的出口，使解析与下载同出口。`forced_route` 为
    /// 已排程的一次性备用链路或解析钉定的出口（仅任务启动路径消费），client 与标签同源于它。
    pub(super) fn task_http_context(
        &self,
        subject: (&str, DownloadProtocol, Option<&ProtocolProxies>),
        proxy_url: &str,
        user_agent: &str,
        queue_id: &str,
        ignore_tls_errors: bool,
        forced_route: Option<ForcedRoute>,
    ) -> Result<TaskEgress, crate::error::DownloadError> {
        let (url, protocol, planned_overrides) = subject;
        let queue_ua = self
            .queue
            .settings
            .get(queue_id)
            .map(|q| q.default_user_agent.as_str())
            .unwrap_or("");
        let resolved_ua = self.resolved_task_ua(user_agent, queue_id);
        let rules = if proxy_url.is_empty() {
            self.proxy_config.rules.clone()
        } else {
            None
        };
        if let Some(rules) = &rules
            && let Some(rule) = rules.first_match(url)
        {
            let proxy = rule.egress().resolve();
            let route = rule.route_label(&proxy);
            let index = rule.index();
            match crate::client_cache::get(
                &proxy,
                resolved_ua,
                ignore_tls_errors,
                crate::tls::HttpVersion::Http1,
            ) {
                Ok(client) => {
                    return Ok(TaskEgress {
                        client,
                        proxy,
                        route,
                        auto_ctx: None,
                        router: Some(Arc::new(crate::egress_router::EgressRouter::new(
                            Arc::clone(rules),
                            Some(index),
                            resolved_ua,
                            ignore_tls_errors,
                        ))),
                        pac: crate::pac_route::PacRouting::Off,
                    });
                }
                Err(e) => {
                    crate::logger::report_error("download-manager", "build proxy-rule client", &e);
                    // base 必须为 None：命中该规则的每个请求都会进入 `client_for`，
                    // 重建失败时报错让任务失败，而不是悄悄走全局 client 泄漏出去。
                    return Ok(TaskEgress {
                        client: self.client.clone(),
                        proxy: self.proxy_config.resolve(),
                        route: "",
                        auto_ctx: None,
                        router: Some(Arc::new(crate::egress_router::EgressRouter::new(
                            Arc::clone(rules),
                            None,
                            resolved_ua,
                            ignore_tls_errors,
                        ))),
                        pac: crate::pac_route::PacRouting::Off,
                    });
                }
            }
        }
        let router = rules.map(|r| {
            Arc::new(crate::egress_router::EgressRouter::new(
                r,
                None,
                resolved_ua,
                ignore_tls_errors,
            ))
        });
        if proxy_url.is_empty()
            && protocol != DownloadProtocol::Ed2k
            && let Some(proxy) = planned_overrides
                .unwrap_or(&self.protocol_proxies)
                .route(protocol)?
        {
            let client = crate::client_cache::get(
                &proxy,
                resolved_ua,
                ignore_tls_errors,
                crate::tls::HttpVersion::Http1,
            )?;
            let route = if proxy.is_active() {
                crate::protocol_proxy::PROXY_ROUTE
            } else {
                crate::protocol_proxy::DIRECT_ROUTE
            };
            return Ok(TaskEgress {
                client,
                proxy,
                route,
                auto_ctx: None,
                router,
                pac: crate::pac_route::PacRouting::Off,
            });
        }
        let pac = self.pac_routing(proxy_url);
        // ProxyMode::Auto 启动期决策（per-task 代理优先级更高，非空时跳过）。
        let auto = if proxy_url.is_empty() {
            self.auto_route_decision(url, resolved_ua, ignore_tls_errors, forced_route)
        } else {
            None
        };
        let (auto_override, (route, auto_ctx)) = match auto {
            Some((proxy, route, ctx)) => (Some(proxy), (route, ctx)),
            None => (None, ("", None)),
        };
        // Auto 判走代理时必须构建专属 client（全局 client 在 Auto 下恒直连）。
        let auto_needs_proxy_client =
            matches!(&auto_override, Some(p) if p.mode != ProxyMode::None);
        let needs_dedicated_client = !proxy_url.is_empty()
            || !user_agent.is_empty()
            || !queue_ua.is_empty()
            || ignore_tls_errors
            || auto_needs_proxy_client;
        // 非 Auto、未命中站点规则：按实际出口给静态标签（全局直连 / 手动 / 系统 /
        // 直连名单 / 任务级代理），任务详情「链路」行与日志都据此说明走的是哪条路。
        let static_route = |proxy: &ProxyConfig| {
            if route.is_empty() {
                crate::auto_proxy::static_route_label(
                    &self.proxy_config.mode,
                    proxy_url,
                    proxy,
                    url,
                )
            } else {
                route
            }
        };
        if !needs_dedicated_client {
            let proxy = auto_override.unwrap_or_else(|| self.proxy_config.resolve());
            let route = static_route(&proxy);
            return Ok(TaskEgress {
                client: self.global_client(&proxy),
                proxy,
                route,
                auto_ctx,
                router,
                pac,
            });
        }

        let proxy = if !proxy_url.is_empty() {
            // `.resolve()`：把 system:// 哨兵（System 模式）现场具体化为
            // Manual/直连，使 FTP 直读 host/port 与 CDN 门槛判定一致生效。
            let proxy = ProxyConfig::from_proxy_url(proxy_url).resolve();
            if proxy.is_active() && proxy.to_proxy_url().is_none() {
                return Err(crate::error::DownloadError::Other(
                    "the proxy set for this task has no host or port".to_owned(),
                ));
            }
            proxy
        } else if let Some(p) = auto_override {
            p
        } else {
            self.proxy_config.resolve()
        };
        let route = static_route(&proxy);
        // 构建失败必须报错：改用全局 client 会让请求带着 Cookie 从别的出口发出。
        let client = crate::client_cache::get(
            &proxy,
            resolved_ua,
            ignore_tls_errors,
            crate::tls::HttpVersion::Http1,
        )?;
        Ok(TaskEgress {
            client,
            proxy,
            route,
            auto_ctx,
            router,
            pac,
        })
    }

    /// 更换任务下载源地址。HTTP 只在实际数据响应证实同一版本时复用断点；
    /// 无证据时保留原断点。返回稳定错误码（供前端映射 i18n）：
    /// `invalid-url` / `task-active` / `task-completed` / `bt-unsupported` /
    /// `not-found` / `protocol-unsupported` / `protocol-mismatch` /
    /// `credential-origin-mismatch` / `checkpoint-unsupported`。
    ///
    /// 约束与行为：
    /// - 仅接受非活跃、非完成任务：downloading(1)/preparing(5) 与
    ///   `rename_task` 同款活跃判定一并拒绝；completed(3) 拒绝；
    ///   pending(0)/paused(2)/error(4) 允许。
    /// - BT 任务（magnet / `torrent-file://` 哨兵）不支持：其"地址"是
    ///   info-hash/本地种子文件，与单链接换源语义不同。
    /// - 新地址若是 `thunder://` 链接先解出真实地址；解出/原始地址都必须
    ///   是 http(s) 或 ftp，且协议分类须与旧地址一致（HTTP↔HTTP、
    ///   FTP↔FTP）——跨协议换源等价于建新任务，不在本方法范围内。
    /// - HTTP 保留原响应证据，供实际 Range 响应验证。FTP 沿用独立的换源规则。
    /// - 旧地址的请求体不能用于新地址；受保护的凭据不能迁移到不同源。
    /// - HLS 先复核新响应，确认是文件后才清掉旧分片。
    ///   不主动切换任务状态——续传或重试由调用方另行触发。
    /// - `new_audio_url`：视频 + 音频轨对任务同时换音频地址（与旧地址同协议分类）；只对已有
    ///   音轨的任务有效，否则 `audio-unsupported`。`None` = 音轨地址不变。
    pub async fn change_task_url(
        &mut self,
        task_id: &str,
        new_url: &str,
        new_audio_url: Option<&str>,
    ) -> Result<(), String> {
        if self.edit_jobs.is_running(task_id) {
            return Err("edit-busy".into());
        }
        let new_url = new_url.trim();
        if new_url.is_empty() {
            return Err("invalid-url".to_string());
        }
        // 旧 writer 还在收尾：它可能恰好完成，成品却来自旧地址。
        if self.runs.is_active(task_id)
            || self.runs.is_stopping(task_id)
            || self.uncommitted.contains_key(task_id)
        {
            return Err("task-active".to_string());
        }
        let t = match self.db.load_task_by_id(task_id).await {
            Ok(Some(t)) => t,
            Ok(None) => return Err("not-found".to_string()),
            Err(e) => return Err(format!("db: {e}")),
        };
        if crate::url_kind::remote_url(&t.url)
            || crate::url_kind::remote_url(new_url)
            || (crate::url_kind::is_ftp_url(&t.url)
                && sqlx::query_scalar::<_, String>(
                    "SELECT task_id FROM subscription_tasks WHERE task_id=$1",
                )
                .bind(task_id)
                .fetch_optional(self.db.pool())
                .await
                .map_err(|e| format!("db: {e}"))?
                .is_some())
        {
            return Err("credential-origin-mismatch".into());
        }
        // status 1/5 而不在 active_tasks 属异常残留，与 rename_task 同款守卫。
        if t.status == 1 || t.status == 5 {
            return Err("task-active".to_string());
        }
        if t.status == 3 {
            return Err("task-completed".to_string());
        }
        if is_bt_url(&t.url) {
            return Err("bt-unsupported".to_string());
        }
        if t.record_flv
            || self
                .db
                .recording_journal(task_id)
                .await
                .map_err(|e| e.to_string())?
                .is_some()
        {
            return Err("protocol-unsupported".into());
        }
        let mut decoded_new = if crate::thunder::is_thunder_url(new_url) {
            crate::thunder::decode_thunder_url(new_url)?
        } else {
            new_url.to_string()
        };
        let old_protocol =
            task_url_protocol(&t.url).ok_or_else(|| "protocol-unsupported".to_string())?;
        let new_protocol =
            task_url_protocol(&decoded_new).ok_or_else(|| "protocol-unsupported".to_string())?;
        if old_protocol != new_protocol {
            return Err("protocol-mismatch".to_string());
        }
        normalize_task_url_scheme(&mut decoded_new);
        let new_audio = match new_audio_url.map(str::trim) {
            None => None,
            Some("") => return Err("invalid-url".to_string()),
            Some(audio) => {
                if task_url_protocol(audio) != Some(old_protocol) {
                    return Err("protocol-mismatch".to_string());
                }
                let current = self
                    .db
                    .load_audio_url(task_id)
                    .await
                    .map_err(|e| format!("db: {e}"))?
                    .ok_or_else(|| "audio-unsupported".to_string())?;
                let mut audio = audio.to_owned();
                normalize_task_url_scheme(&mut audio);
                (current != audio).then_some(audio)
            }
        };
        if t.url == decoded_new && new_audio.is_none() {
            return Ok(());
        }
        if old_protocol == "http" {
            let audio = self
                .db
                .load_audio_url(task_id)
                .await
                .map_err(|error| format!("db: {error:#}"))?;
            let primary = std::iter::once((t.url.as_str(), decoded_new.as_str()));
            let mut crosses_origin = false;
            for (old, new) in primary.chain(audio.as_deref().zip(new_audio.as_deref())) {
                let old_url = reqwest::Url::parse(old).map_err(|_| "invalid-url".to_owned())?;
                let new_url = reqwest::Url::parse(new).map_err(|_| "invalid-url".to_owned())?;
                if !new_url.username().is_empty() || new_url.password().is_some() {
                    return Err("invalid-url".to_owned());
                }
                crosses_origin |= !crate::credential_scope::same_origin(&old_url, &new_url);
            }
            if crosses_origin {
                let (cookies, referrer, headers) = crate::task_edit::stored_context(&self.db, &t)
                    .await
                    .map_err(|error| format!("db: {error:#}"))?;
                if !cookies.is_empty()
                    || !referrer.is_empty()
                    || headers
                        .keys()
                        .any(|name| !name.eq_ignore_ascii_case("user-agent"))
                    || !t.properties.auth_ref.is_empty()
                {
                    return Err(CHANGE_URL_CREDENTIAL_ORIGIN_ERROR.to_owned());
                }
            }
            let resolver_item = self
                .db
                .get_task_resolver_item(task_id)
                .await
                .map_err(|error| format!("db: {error:#}"))?;
            if !resolver_item.is_empty() {
                return Err(CHANGE_URL_CHECKPOINT_ERROR.to_owned());
            }
            let dash_or_pair = audio.is_some()
                || crate::url_kind::is_dash_url(&t.url)
                || crate::url_kind::is_dash_url(&decoded_new);
            // Legacy live checkpoints cannot authenticate a new source. The
            // recording store's versioned identity permits the replacement HLS
            // adapter to prove continuity (or refuse without changing bytes).
            if self
                .db
                .get_config(&format!("hls_resume_{task_id}"))
                .await
                .map_err(|error| format!("db: {error:#}"))?
                .as_deref()
                .is_some_and(|raw| {
                    crate::hls_downloader::has_live_recording(raw)
                        && !crate::recording::store::identity(raw)
                            .is_some_and(|id| id.starts_with("hls:"))
                })
            {
                return Err(CHANGE_URL_CHECKPOINT_ERROR.to_owned());
            }
            let new_hls = crate::url_kind::is_hls_url(&decoded_new);
            if (dash_or_pair || new_hls || crate::url_kind::is_hls_url(&t.url))
                && !self
                    .never_started(&t)
                    .await
                    .map_err(|error| format!("db: {error:#}"))?
            {
                // Legacy HLS tasks can lack a capture hint. Only persisted evidence
                // permits a playlist restart or a plain HTTP resume across a URL change.
                let supported = !dash_or_pair
                    && (t.hls_hint
                        || self
                            .db
                            .has_hls_source_evidence(task_id)
                            .await
                            .map_err(|error| format!("db: {error:#}"))?
                        || (!new_hls
                            && self
                                .db
                                .has_http_download_checkpoint(task_id)
                                .await
                                .map_err(|error| format!("db: {error:#}"))?));
                if !supported {
                    return Err(CHANGE_URL_CHECKPOINT_ERROR.to_owned());
                }
            }
        }
        if let Err(e) = self
            .db
            .replace_task_sources(task_id, &decoded_new, new_audio.as_deref())
            .await
        {
            log_info!("[manager] change_task_url {} db error: {}", task_id, e);
            return Err(format!("db: {e}"));
        }
        if let Some(queued) = self.queue.pending.get_mut(task_id) {
            // 未起跑的排队项也得从持久化状态恢复，不能再拿入队时的地址和提示启动。
            queued.is_resume = true;
            queued.url.clone_from(&decoded_new);
        }
        if !t.error_message.is_empty()
            && let Err(e) = self.db.update_task_status(task_id, t.status, "").await
        {
            log_info!(
                "[manager] change_task_url {} clear error_message error: {}",
                task_id,
                e
            );
        }
        if old_protocol != "http"
            && let Err(e) = self.db.set_task_validator(task_id, "", "").await
        {
            log_info!(
                "[manager] change_task_url {} clear validator error: {}",
                task_id,
                e
            );
        }
        if let Err(e) = self.db.clear_task_response_naming(task_id).await {
            log_info!(
                "[manager] change_task_url {} clear response naming evidence error: {}",
                task_id,
                e
            );
        }
        self.forget(task_id);
        // 换上的是普通链接（库里的非 GET 方法已随换源清空）：旧表单事务不再适用。
        self.replayable_requests.remove(task_id);
        self.hls_sessions.remove(task_id);
        self.queue.pending.reload_on_start(task_id);
        log_info!(
            "[manager] change_task_url {}: '{}' -> '{}'",
            task_id,
            t.url,
            decoded_new
        );
        self.send_tasks_snapshot().await;
        Ok(())
    }
}
