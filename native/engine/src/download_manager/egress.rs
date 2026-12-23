//! 代理、站点规则、多网卡与任务级出口。

use super::DownloadManager;
use super::ForcedRoute;
use super::create::task_url_protocol;
use super::retry_state::AutoFailoverTarget;
use crate::auto_proxy::pick_auto_takeoff_weighted;
use crate::events::EngineEvent;
use crate::http_exchange::ActiveRequestIdentity;
use crate::job::DownloadParams;
use crate::logger::log_info;
use crate::protocol_proxy::ProtocolProxies;
use crate::proxy_config::ProxyConfig;
use crate::proxy_config::ProxyMode;
use reqwest::Client;
use std::collections::HashMap;
use std::sync::Arc;

/// 纯函数：Auto 起飞路径选择。`paths[0]` 恒为直连，其余为候选代理（按候选
/// 顺序：手动在前、系统在后）；`blocked[i]` = 该路径近期断在传输层
/// （[`crate::route_health::path_blocked`]）。
///
/// - 直连可用：最快的可用代理先验 ≥ 直连先验 × [`AUTO_START_PROXY_RATIO`]
///   （直连无先验视为 0）才以代理起飞，否则直连——保留多 CDN 聚合资格；
/// - 直连近期走不通：在可用代理里按先验择优（无先验视为 0，同分取候选顺序
///   靠前者）——不再每个任务都先撞一次被墙的直连；
/// - 全部路径都走不通：失败记录不可区分优劣，回到无阻断时的先验规则。
#[cfg(test)]
pub(crate) fn pick_auto_takeoff(
    paths: &[crate::auto_proxy::PathCandidate],
    blocked: &[bool],
) -> usize {
    let default_weights = vec![crate::auto_proxy::AUTO_START_MIN_PRIOR_WEIGHT; paths.len()];
    pick_auto_takeoff_weighted(paths, blocked, &default_weights)
}

/// 两份全局代理配置的出口是否相同（站点规则不计：规则单独变化走
/// [`DownloadManager::set_proxy_rules`]，不重建运行中任务的连接）。
pub(super) fn same_global_egress(a: &ProxyConfig, b: &ProxyConfig) -> bool {
    a.mode == b.mode
        && a.proxy_type == b.proxy_type
        && a.host == b.host
        && a.port == b.port
        && a.username == b.username
        && a.password == b.password
        && a.no_proxy_list == b.no_proxy_list
}

/// 运行中任务的出口是否由站点规则钉住、且换全局配置前后规则给出同一出口（此时全局出口
/// 变化不改变它的实际出口，无需重建连接）。本次起跑走的是规则出口（`auto_route` 为
/// `rule:*`）才算；规则在四种模式下都首条命中，`direct` / `system` / `custom` 动作与全局
/// 设置无关，`manual` 动作随全局手动字段变化（规则集按新手动字段重编，出口不再相同）。
pub(super) fn egress_pinned_by_rule(
    task: &crate::model::TaskInfo,
    old_rules: Option<&crate::proxy_config::rules::ProxyRuleSet>,
    new_rules: Option<&crate::proxy_config::rules::ProxyRuleSet>,
) -> bool {
    if !crate::route::is_rule_label(&task.auto_route) {
        return false;
    }
    let url = task.url.as_str();
    match (
        old_rules.and_then(|rules| rules.first_match(url)),
        new_rules.and_then(|rules| rules.first_match(url)),
    ) {
        (Some(old), Some(new)) => old.egress().same_as(new.egress()),
        _ => false,
    }
}

/// [`DownloadManager::task_http_context`] 的产物：任务出口及其逐请求规则路由。
pub(crate) struct TaskEgress {
    pub(crate) client: Client,
    pub(crate) proxy: ProxyConfig,
    /// 路由标签：Auto 决策标签、站点规则标签（`rule:*`），或空串。
    pub(crate) route: &'static str,
    pub(crate) auto_ctx: Option<Arc<crate::auto_proxy::AutoProxyCtx>>,
    /// 站点规则的逐请求路由器；任务显式指定了代理或没有启用规则时为 `None`。
    pub(crate) router: Option<Arc<crate::egress_router::EgressRouter>>,
    pub(crate) pac: crate::pac_route::PacRouting,
}

/// 站点 Basic 认证凭据库的批内会话：首次需要时读取一次，新保存的凭据在
/// 内存中累积、批末最多写回一次。
#[derive(Default)]
pub(super) struct SiteAuthSession {
    store: Option<std::collections::BTreeMap<String, crate::site_auth::SiteCredential>>,
    /// 读取失败后本批不再重试（已记录一次警告）；失败时绝不能用空库覆盖。
    unavailable: bool,
    /// 有新保存的凭据待写回。
    dirty: bool,
}

pub(super) type SiteUserAgentRules = Option<Arc<crate::site_user_agent::Rules>>;

impl DownloadManager {
    /// 构造市场客户端；每次读取市场源，沿用当前已应用的代理配置。
    #[cfg(feature = "plugins")]
    pub async fn market_client(
        &self,
    ) -> Result<Option<crate::plugin::MarketClient>, crate::plugin::MarketError> {
        let Some(pm) = self.plugin_manager.clone() else {
            return Ok(None);
        };
        let all = self.db.get_all_config().await.map_err(|error| {
            crate::plugin::PluginError::Runtime(format!("读取市场配置失败: {error:#}"))
        })?;
        let sources = crate::plugin::MarketClient::source_config(&all);
        crate::plugin::MarketClient::new(pm, self.db.clone(), sources, &self.proxy_config).map(Some)
    }

    /// 起跑出口输入（一次性消费）：插件解析过的任务以源链接定出口并钉定解析所用路径；
    /// 否则用已排程的一次性备用链路与当前协议配置。
    pub(super) fn take_start_route(
        &mut self,
        task_id: &str,
    ) -> (
        Option<String>,
        Option<ForcedRoute>,
        Option<Arc<ProtocolProxies>>,
        SiteUserAgentRules,
    ) {
        let pending = self.retry.take_failover(task_id).map(ForcedRoute::failover);
        #[cfg(feature = "plugins")]
        if let Some(resolved) = self.resolved_egress.remove(task_id) {
            return (
                Some(resolved.subject_url),
                resolved.pin.or(pending),
                Some(resolved.protocol_overrides),
                resolved.site_user_agent_rules,
            );
        }
        (None, pending, None, self.site_user_agent_rules.clone())
    }

    /// Update the Multi-CDN aggregation toggle (config `cdn_multi_enabled`).
    pub fn set_cdn_multi_enabled(&mut self, v: bool) {
        self.cdn_multi_enabled = v;
    }

    /// Update the CDN acceleration network toggle (config `cdn_crowd_enabled`).
    /// 关闭时同时清空待上传样本。
    pub fn set_cdn_crowd_enabled(&mut self, v: bool) {
        self.cdn_crowd_enabled = v;
        crate::cdn::set_crowd_enabled(v, &self.db);
    }

    /// Update the multi-NIC aggregation toggle (config `multi_nic_enabled`).
    pub fn set_multi_nic_enabled(&mut self, v: bool) {
        self.multi_nic_enabled = v;
    }

    /// Update the Multi-CDN per-task pinned-node cap (config `cdn_max_nodes`).
    /// 0 = 自动档（按文件大小/并发推导）；1..=8 手动值。兜底 clamp 杜绝
    /// 越界配置。
    pub fn set_cdn_max_nodes(&mut self, v: i32) {
        self.cdn_max_nodes = v.clamp(0, crate::cdn::MAX_NODES_LIMIT as i32);
    }

    /// Update the cloud hints base origin (config `cdn_hints_base`，空 =
    /// 禁用；仅接受 https)。
    pub fn set_cdn_hints_base(&mut self, base: &str) {
        crate::cdn::hints::set_base(base);
    }

    /// Update the cloud-issued ECS probe subnets (config `cdn_ecs_subnets`，
    /// JSON 字符串数组，IPv4 CIDR)。
    pub fn set_cdn_ecs_subnets(&mut self, json: &str) {
        crate::cdn::resolver::set_ecs_subnets(json);
    }

    /// agent `cdn_worker` 遥测上报完成（config `cdn_pending_reports` 写空）→ 清空引擎侧
    /// 待上传样本缓冲。
    pub fn clear_cdn_pending_reports(&mut self) {
        crate::cdn::telemetry::clear();
    }

    /// 同步落盘遥测缓冲（agent `cdn_worker` 读 config 前经 daemon 调用，
    /// 保证上报读到全部内存样本，见 telemetry::flush 文档）。
    pub async fn flush_cdn_pending_reports(&self) {
        crate::cdn::telemetry::flush(&self.db).await;
    }

    fn invalidate_system_client(&self) {
        *self
            .system_client
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Update proxy configuration.  Rebuilds the shared HTTP client so that
    /// all **new** downloads use the updated proxy settings.
    ///
    /// 全局出口确有变化时（模式 / 端点 / 凭据 / 直连名单，不含站点规则），运行中、
    /// 跟随全局代理且**能按已有分段断点续传**的 HTTP / FTP 任务会被静默**暂停 → 恢复**
    /// 以按新出口重建连接（各段从已下载偏移续传，同 [`Self::set_task_segments`]；
    /// Boost 不受影响）。范围见 [`Self::reconnect_global_proxy_tasks`]；出口未变的重复
    /// 保存不打断任何任务。
    ///
    /// Returns `Err` if the new client cannot be built (e.g. invalid SOCKS URL).
    pub async fn set_proxy_config(
        &mut self,
        config: ProxyConfig,
    ) -> Result<(), crate::error::DownloadError> {
        log_info!(
            "[manager] updating proxy config: mode={}, type={}, host={}, port={}",
            config.mode.as_str(),
            config.proxy_type.as_str(),
            config.host,
            config.port,
        );
        let new_client = crate::http_client::build_client(&config, &self.global_user_agent)?;
        let egress_changed = !same_global_egress(&self.proxy_config, &config);
        let old_rules = self.proxy_config.rules.clone();
        self.client = new_client;
        self.invalidate_system_client();
        self.proxy_config = config;
        #[cfg(feature = "bt")]
        self.bt_guard.set_proxy(self.proxy_config.clone());
        // 仅 `useProxy` 端点用得上，但出口变了就得跟着重建。
        self.webhook.set_proxy_config(&self.proxy_config);
        // 插件 `flux.fetch` / yt-dlp 与下载任务同一出口（GitHub 加速等测速请求随之换代理）。
        #[cfg(feature = "plugins")]
        if let Some(bridge) = &self.plugin_bridge
            && let Err(error) = bridge.set_proxy_config(&self.proxy_config)
        {
            crate::logger::report_warning("plugin", "rebuild_bridge_proxy", &error);
        }
        // 网络出口变化：域名连接上限是对【旧出口】的服务器策略观察，
        // 换代理后不再可信，清空重学（内存 + 持久化）。
        crate::segment_coordinator::clear_domain_conn_caps(&self.db);
        // ProxyMode::Auto 的路径先验同理：旧估计针对旧候选代理/旧出口，
        // 全部作废（持久化先验 + failover 标记，避免过期标签误导可追溯性；
        // 指纹只覆盖系统代理，手动字段变更必须在此清）。
        self.retry.forget_all_failover();
        crate::route_health::clear_all(&self.db);
        if egress_changed {
            self.reconnect_global_proxy_tasks(old_rules.as_deref())
                .await;
        }
        Ok(())
    }

    /// 让运行中、跟随全局代理的任务按当前全局出口重建连接（[`Self::set_proxy_config`]
    /// 调用）。只处理已 spawn 下载器的活跃任务：排队中、等待重试、off-actor 解析中的
    /// 任务起跑时本就按新出口构建 client。
    ///
    /// 打断一次必须不丢进度、不重新解析，见 [`Self::reconnect_preserves_progress`]；
    /// 不满足的任务（单流 / 源站不支持 Range、HLS / DASH、插件解析、任务级固定代理、
    /// BT / eD2K）保持旧连接，下次起跑自然用上新出口。出口由站点规则钉住且新旧规则给出
    /// 同一出口的任务（`old_rules` 是换配置前的规则集）不受全局出口影响，同样不打断。
    async fn reconnect_global_proxy_tasks(
        &mut self,
        old_rules: Option<&crate::proxy_config::rules::ProxyRuleSet>,
    ) {
        let running: Vec<String> = self
            .runs
            .iter_active()
            .filter(|(_, entry)| entry.handle.is_some() && !entry.is_bt)
            .map(|(task_id, _)| task_id.clone())
            .collect();
        for task_id in running {
            let task = match self.db.load_task_by_id(&task_id).await {
                Ok(Some(task)) => task,
                Ok(None) => continue,
                Err(error) => {
                    crate::logger::report_error(
                        "download-manager",
                        "load task for proxy reconnect",
                        &error,
                    );
                    continue;
                }
            };
            if egress_pinned_by_rule(&task, old_rules, self.proxy_config.rules.as_deref()) {
                continue;
            }
            match self.reconnect_preserves_progress(&task).await {
                Ok(true) => {}
                Ok(false) => {
                    log_info!(
                        "[manager] task {} 无法按已有分段续传（探测中 / 单流 / 需重新解析），保持旧出口至下次起跑",
                        task_id
                    );
                    continue;
                }
                Err(error) => {
                    crate::logger::report_error(
                        "download-manager",
                        "check proxy reconnect eligibility",
                        &error,
                    );
                    continue;
                }
            }
            log_info!(
                "[manager] task {} 跟随全局代理，按新出口重建连接（分段续传）",
                task_id
            );
            // 静默暂停保留槽位与 Boost，随后的恢复在旧 writer 退出（TaskDone）后起飞。
            self.pause_task_for_reconnect(&task_id).await;
            self.resume_task(&task_id).await;
        }
    }

    /// 只替换站点代理规则（`proxy_rules` 单独变化时）。全局出口不变，因此**不**
    /// 重建全局 client，也不清 route_health、域名连接上限与 Auto failover 状态；
    /// 已运行任务沿用启动时的规则快照，之后开始/恢复的任务与新请求使用新规则。
    pub fn set_proxy_rules(
        &mut self,
        rules: Option<Arc<crate::proxy_config::rules::ProxyRuleSet>>,
    ) {
        let count = rules.as_ref().map_or(0, |r| r.len());
        self.proxy_config.rules = rules;
        #[cfg(feature = "bt")]
        self.bt_guard.set_proxy(self.proxy_config.clone());
        // 插件 `flux.fetch` / yt-dlp 同样按规则选出口。
        #[cfg(feature = "plugins")]
        if let Some(bridge) = &self.plugin_bridge
            && let Err(error) = bridge.set_proxy_config(&self.proxy_config)
        {
            crate::logger::report_warning("plugin", "rebuild_bridge_proxy", &error);
        }
        log_info!("[manager] proxy rules updated: {} enabled rule(s)", count);
    }

    /// Change a task's proxy and reconnect active transfers without restarting the host.
    ///
    /// Paused / queued tasks retain their state; failed tasks retry immediately.
    /// Existing writer generations finish before replacement connections start.
    /// Non-resumable transfers may restart from zero and live streams may have gaps.
    /// Empty follows global routing; BT / eD2K and completed tasks are rejected.
    pub async fn set_task_proxy(&mut self, task_id: &str, proxy_url: &str) -> Result<(), String> {
        if self.edit_jobs.is_running(task_id) {
            return Err("edit-busy".into());
        }
        let proxy_url = proxy_url.trim();
        let proxy_url = if matches!(
            proxy_url,
            ProxyConfig::DIRECT_SENTINEL | ProxyConfig::SYSTEM_SENTINEL
        ) {
            proxy_url
        } else {
            proxy_url.strip_suffix('/').unwrap_or(proxy_url)
        };
        if !proxy_url.is_empty()
            && proxy_url != ProxyConfig::DIRECT_SENTINEL
            && proxy_url != ProxyConfig::SYSTEM_SENTINEL
        {
            let parsed = url::Url::parse(proxy_url).map_err(|_| "invalid-proxy".to_owned())?;
            if crate::proxy_config::ProxyType::parse_str(parsed.scheme()).is_none()
                || parsed.host_str().is_none()
                || proxy_url
                    .rsplit(':')
                    .next()
                    .and_then(|port| port.parse::<u16>().ok())
                    .is_none_or(|port| port == 0)
                || !proxy_url.starts_with(parsed.scheme())
                || !matches!(parsed.path(), "" | "/")
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return Err("invalid-proxy".to_owned());
            }
            reqwest::Proxy::all(proxy_url).map_err(|_| "invalid-proxy".to_owned())?;
        }
        let task = self
            .db
            .load_task_by_id(task_id)
            .await
            .map_err(|error| format!("db: {error:#}"))?
            .ok_or_else(|| "not-found".to_owned())?;
        if task.status == 3 {
            return Err("task-completed".to_owned());
        }
        if task_url_protocol(&task.url).is_none() {
            return Err("protocol-unsupported".to_owned());
        }
        if task.proxy_url == proxy_url {
            if task.status == 4 {
                self.resume_task(task_id).await;
            }
            return Ok(());
        }
        // Persist first: a failed write must not disturb an otherwise healthy transfer.
        self.db
            .update_task_proxy(task_id, proxy_url)
            .await
            .map_err(|error| format!("db: {error:#}"))?;
        if let Some(queued) = self.queue.pending.get_mut(task_id) {
            proxy_url.clone_into(&mut queued.proxy_url);
        }
        self.retry.forget_failover(task_id);
        let active = self.runs.is_active(task_id)
            || self
                .runs
                .stopping(task_id)
                .is_some_and(|pending| pending.resume_requested)
            || matches!(task.status, 1 | 5);
        if active {
            // Cancels off-actor resolve as well: signed URLs must be resolved on the new exit.
            self.pause_task_for_reconnect(task_id).await;
        }
        if active || task.status == 4 {
            self.resume_task(task_id).await;
        }
        Ok(())
    }

    /// Get a reference to the current proxy configuration.
    pub fn proxy_config(&self) -> &ProxyConfig {
        &self.proxy_config
    }

    /// Update global user-agent string.  Rebuilds the shared HTTP client so
    /// that all **new** downloads use the updated UA.  Already-running
    /// downloads keep their existing client and are unaffected.
    ///
    /// Empty string = revert to the built-in downloader UA.
    pub fn set_user_agent(&mut self, ua: String) -> Result<(), crate::error::DownloadError> {
        log_info!("[manager] updating global_user_agent: {}", ua);
        let new_client = crate::http_client::build_client(&self.proxy_config, &ua)?;
        self.client = new_client;
        self.invalidate_system_client();
        self.global_user_agent = ua;
        Ok(())
    }

    /// Install validated defaults for the next download start or resume.
    /// A running task retains the snapshot it started with.
    pub fn set_site_user_agent_rules(&mut self, rules: Option<Arc<crate::site_user_agent::Rules>>) {
        self.site_user_agent_rules = rules;
    }

    /// HTTP Basic 认证注入（见 [`crate::site_auth`]）。
    ///
    /// - `http_user` 非空：生成 `Authorization: Basic` 覆盖 extra_headers 中
    ///   既有同名头；`save` 为 true 且 URL 属 http(s) 时按站点键并入会话凭据库，
    ///   由 [`Self::flush_site_auth`] 批末写回。
    /// - `http_user` 为空：extra_headers 无 Authorization 且站点凭据库命中
    ///   该 URL 的站点键时自动注入。
    ///
    /// 凭据库读写失败仅记日志，不阻断建任务。
    pub(super) async fn apply_site_auth(
        &self,
        session: &mut SiteAuthSession,
        url: &str,
        extra_headers: &mut HashMap<String, String>,
        http_user: &str,
        http_password: &str,
        save: bool,
    ) {
        use crate::site_auth;
        if !http_user.is_empty() {
            site_auth::inject_basic_auth(extra_headers, http_user, http_password);
            if save
                && let Some(key) = site_auth::site_key(url)
                && self.load_site_auth_store(session).await
                && let Some(store) = session.store.as_mut()
            {
                store.insert(
                    key,
                    site_auth::SiteCredential {
                        user: http_user.to_string(),
                        pass: http_password.to_string(),
                    },
                );
                session.dirty = true;
            }
            return;
        }
        if site_auth::has_authorization(extra_headers) {
            return;
        }
        let Some(key) = site_auth::site_key(url) else {
            return;
        };
        if !self.load_site_auth_store(session).await {
            return;
        }
        if let Some(cred) = session.store.as_ref().and_then(|store| store.get(&key)) {
            site_auth::inject_basic_auth(extra_headers, &cred.user, &cred.pass);
            log_info!("[site-auth] applied saved credential for {}", key);
        }
    }

    /// 确保会话已载入凭据库（每个会话至多读一次库）；读取失败返回 `false`。
    async fn load_site_auth_store(&self, session: &mut SiteAuthSession) -> bool {
        if session.store.is_some() {
            return true;
        }
        if session.unavailable {
            return false;
        }
        match self
            .db
            .get_config(crate::site_auth::SITE_AUTH_CONFIG_KEY)
            .await
        {
            Ok(value) => {
                session.store = Some(crate::site_auth::parse_store(&value.unwrap_or_default()));
                true
            }
            Err(error) => {
                crate::logger::report_warning(
                    "download-manager",
                    "load site credential store",
                    &error,
                );
                session.unavailable = true;
                false
            }
        }
    }

    /// 把本批新保存的站点凭据一次性写回（无变更不写）。
    pub(super) async fn flush_site_auth(&self, session: &mut SiteAuthSession) {
        if !session.dirty {
            return;
        }
        let Some(store) = session.store.as_ref() else {
            return;
        };
        session.dirty = false;
        if let Err(e) = self
            .db
            .set_config(
                crate::site_auth::SITE_AUTH_CONFIG_KEY,
                &crate::site_auth::serialize_store(store),
            )
            .await
        {
            log_info!("[site-auth] save credential error: {}", e);
        }
    }

    /// 折算多 CDN 聚合的任务级输入（方案 §3.2 的 manager 侧条件）：
    /// 全局开关 && 未忽略 TLS 错误（§1.2 规则 1）&& 无有效代理（任务级或
    /// 全局级，含 System 解析结果；§11-5 代理路由优先，钉 IP 让位）。
    /// URL scheme/Range 验证/域名级条件由下载路径继续校验。
    pub(super) fn cdn_task_input(
        &self,
        ignore_tls_errors: bool,
        task_proxy: &ProxyConfig,
        user_agent: &str,
    ) -> crate::cdn::CdnTaskInput {
        use crate::proxy_config::ProxyMode;
        let (enabled, crowd) = crate::cdn::task_routes(
            self.cdn_multi_enabled,
            self.cdn_crowd_enabled,
            task_proxy.mode == ProxyMode::None,
            ignore_tls_errors,
        );
        crate::cdn::CdnTaskInput {
            enabled,
            crowd,
            max_nodes: self
                .cdn_max_nodes
                .clamp(0, crate::cdn::MAX_NODES_LIMIT as i32) as usize,
            user_agent: user_agent.to_string(),
        }
    }

    /// 本任务的系统 PAC 路由：任务级代理优先（不参与）；全局 System / Auto 时
    /// 由 spawned task 起跑前按链接修正出口（[`crate::pac_route`]）。
    pub(super) fn pac_routing(&self, task_proxy_url: &str) -> crate::pac_route::PacRouting {
        use crate::pac_route::PacRouting;
        if !task_proxy_url.is_empty() {
            return PacRouting::Off;
        }
        match self.proxy_config.mode {
            ProxyMode::System => PacRouting::System,
            ProxyMode::Auto => PacRouting::Auto,
            ProxyMode::None | ProxyMode::Manual => PacRouting::Off,
        }
    }

    /// 折算多网卡聚合的任务级输入：全局开关关闭 → `None`（多段路径零行为
    /// 变化）。任务走代理（任务级/全局级，含 System 解析结果）或持有 Auto
    /// 多路径上下文时出口是代理，标记 `blocked_by_proxy`，coordinator 只上报
    /// `links_off/proxy` 不做规划。其余条件（地址族、VPN、同局域网）由
    /// [`crate::multi_nic::prepare_links`] 在下载路径上判定。
    pub(super) fn multi_nic_input(
        &self,
        ignore_tls_errors: bool,
        task_proxy: &ProxyConfig,
        has_auto_paths: bool,
        user_agent: &str,
    ) -> Option<Arc<crate::multi_nic::MultiNicInput>> {
        use crate::proxy_config::ProxyMode;
        self.multi_nic_enabled.then(|| {
            Arc::new(crate::multi_nic::MultiNicInput {
                user_agent: user_agent.to_string(),
                ignore_tls_errors,
                blocked_by_proxy: task_proxy.mode != ProxyMode::None || has_auto_paths,
            })
        })
    }

    /// `ProxyMode::Auto` 的启动期路由决策（每任务一次）。
    ///
    /// 常规启动构造多路径上下文：直连与全部候选代理都是节点池里的路径，
    /// 按跨任务先验选起飞路径（[`pick_auto_takeoff`]：近期走不通的路径不
    /// 起飞；代理先验须领先直连 [`AUTO_START_PROXY_RATIO`] 倍才以代理起飞），
    /// 其余路径作为备选——探测阶段由 [`crate::auto_probe`] 错峰竞速，多段
    /// 下载中由 coordinator 同窗实测调度。局部续传同样适用——每个分段请求
    /// 都经 validator 校验，路径不一致在写盘前被拒绝。`forced_route` 来自
    /// 一次性备用链路或插件解析钉定的出口：它独立于通用自动重试配额、优先于先验，
    /// 且只走单一路径（仍带无备选的上下文，使该路径的实测速率回写跨任务先验）。
    pub(super) fn auto_route_decision(
        &self,
        url: &str,
        user_agent: &str,
        ignore_tls_errors: bool,
        forced_route: Option<ForcedRoute>,
    ) -> Option<(
        ProxyConfig,
        &'static str,
        Option<Arc<crate::auto_proxy::AutoProxyCtx>>,
    )> {
        use crate::auto_proxy::{self, AutoProxyCtx, PathCandidate};
        use crate::route;
        use crate::route::RoutePath;
        if self.proxy_config.mode != ProxyMode::Auto {
            return None;
        }
        let host = crate::conn_policy::extract_host(url);
        // 单路径上下文：无备选，仅用于把该路径的实测速率回写先验。
        let single_path = |route: RoutePath, label: &'static str| {
            host.clone().filter(|_| !ignore_tls_errors).map(|host| {
                Arc::new(AutoProxyCtx {
                    start_prior_bps: crate::route_health::path_prior(&host, route).map(|p| p.bps),
                    host,
                    user_agent: user_agent.to_string(),
                    start_route: route,
                    start_label: label,
                    alternates: Vec::new(),
                    replay_safety: crate::auto_proxy::UrlReplaySafety::SingleShot,
                })
            })
        };
        if let Some(ForcedRoute {
            target: AutoFailoverTarget::Direct,
            label,
        }) = forced_route
        {
            return Some((
                ProxyConfig::default(),
                label,
                single_path(RoutePath::Direct, label),
            ));
        }
        let candidates = auto_proxy::resolve_candidates(&self.proxy_config);
        if candidates.is_empty() {
            return Some((ProxyConfig::default(), route::DIRECT, None));
        }
        if let Some(ForcedRoute {
            target: AutoFailoverTarget::Proxy(source),
            label,
        }) = forced_route
        {
            if let Some(candidate) = candidates
                .iter()
                .find(|candidate| candidate.source == source)
            {
                return Some((
                    candidate.config.clone(),
                    label,
                    single_path(RoutePath::Proxy(source), label),
                ));
            }
            return Some((
                ProxyConfig::default(),
                route::DIRECT_FAILOVER,
                single_path(RoutePath::Direct, route::DIRECT_FAILOVER),
            ));
        }
        // 非 HTTP(S) 协议（blob:/data:/file:/ftp:/magnet:/ed2k: 等）不参与 Auto 多路径。
        let Ok(parsed) = url::Url::parse(url) else {
            return Some((ProxyConfig::default(), route::DIRECT, None));
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            return Some((ProxyConfig::default(), route::DIRECT, None));
        }
        let Some(host) = host else {
            return Some((ProxyConfig::default(), route::DIRECT, None));
        };
        // validator 不一致（代理命中不同 CDN edge）的 host：只走直连。
        if crate::route_health::no_switch_active(&host) {
            return Some((ProxyConfig::default(), route::DIRECT, None));
        }
        let prior = |route: RoutePath| crate::route_health::path_prior(&host, route);
        let mut paths: Vec<PathCandidate> = Vec::with_capacity(candidates.len() + 1);
        let mut prior_weights: Vec<f64> = Vec::with_capacity(candidates.len() + 1);
        let direct_p = prior(RoutePath::Direct);
        paths.push(PathCandidate {
            route: RoutePath::Direct,
            config: ProxyConfig::default(),
            prior_bps: direct_p.map(|p| p.bps),
        });
        prior_weights.push(direct_p.map_or(0.0, |p| p.weight));
        for candidate in candidates {
            let route = RoutePath::Proxy(candidate.source);
            let p = prior(route);
            paths.push(PathCandidate {
                route,
                config: candidate.config,
                prior_bps: p.map(|x| x.bps),
            });
            prior_weights.push(p.map_or(0.0, |x| x.weight));
        }
        let blocked: Vec<bool> = paths
            .iter()
            .map(|p| crate::route_health::path_blocked(&host, p.route))
            .collect();
        let start_index = pick_auto_takeoff_weighted(&paths, &blocked, &prior_weights);
        let start = paths.remove(start_index);
        let label = match start.route {
            // Auto 候选只含直连与代理；网卡链路只由多网卡聚合在 coordinator 挂入。
            RoutePath::Direct | RoutePath::Link(_) => route::DIRECT,
            RoutePath::Proxy(source) => route::with_source(route::PROXY_CACHED, source),
        };
        let exit_pinned = crate::route_health::exit_pinned_active(&host);
        let (alternates, replay_safety) = if exit_pinned {
            (Vec::new(), crate::auto_proxy::UrlReplaySafety::SingleShot)
        } else {
            (paths, crate::auto_proxy::UrlReplaySafety::Guarded)
        };
        // 忽略 TLS 错误的任务不做多路径（备选路径 client 恒校验证书）。
        let ctx = (!ignore_tls_errors).then(|| {
            Arc::new(AutoProxyCtx {
                host,
                user_agent: user_agent.to_string(),
                start_route: start.route,
                start_prior_bps: start.prior_bps,
                start_label: label,
                alternates,
                replay_safety,
            })
        });
        Some((start.config, label, ctx))
    }

    /// 全局 client。System 代理模式下按系统代理设置的指纹缓存：系统代理开关/地址
    /// 变化时才重建（构建一次约 70ms，不能每任务重建），使新任务的出口与
    /// `resolve()` 得到的代理保持一致；其余模式直接复用 `self.client`。
    pub(super) fn global_client(&self, resolved: &ProxyConfig) -> Client {
        if self.proxy_config.mode != ProxyMode::System {
            return self.client.clone();
        }
        let fingerprint = crate::client_cache::proxy_fingerprint(resolved);
        let mut slot = self
            .system_client
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((cached, client)) = slot.as_ref()
            && *cached == fingerprint
        {
            return client.clone();
        }
        match crate::http_client::build_client(&self.proxy_config, &self.global_user_agent) {
            Ok(client) => {
                *slot = Some((fingerprint, client.clone()));
                client
            }
            Err(e) => {
                log_info!("[manager] failed to rebuild system-proxy client: {}", e);
                self.client.clone()
            }
        }
    }

    /// 起跑出口落库 + 广播 + 日志。`route` 为空（出口 client 构建失败退回全局直连）
    /// 时写空串清除旧标签、不广播。`endpoint` 是 [`ProxyConfig::log_endpoint`] /
    /// BT 会话出口的脱敏端点（永不含凭据），只进日志：用户据此核对
    /// 「任务到底走了哪个代理」，例如本机代理软件回的 502 与源站 502 的区分。
    pub(super) async fn publish_task_route(&self, task_id: &str, route: &str, endpoint: &str) {
        log_info!(
            "[route] task {} egress route={} endpoint={}",
            task_id,
            if route.is_empty() { "-" } else { route },
            endpoint
        );
        if let Err(e) = self.db.set_task_auto_route(task_id, route).await {
            log_info!("[manager] task {} auto_route 落库失败: {e:#}", task_id);
        }
        if !route.is_empty() {
            self.sink.emit(EngineEvent::TaskRouteChanged {
                task_id: task_id.to_owned(),
                route: route.to_owned(),
            });
        }
    }

    /// 设置里填写的手动代理（与当前全局模式无关），不含站点规则。
    pub(crate) fn manual_proxy_config(&self) -> ProxyConfig {
        ProxyConfig {
            mode: ProxyMode::Manual,
            no_proxy_list: String::new(),
            rules: None,
            ..self.proxy_config.clone()
        }
    }

    pub(super) fn track_active_identity(
        &mut self,
        params: &DownloadParams,
    ) -> Option<Arc<ActiveRequestIdentity>> {
        let entry = self.runs.active_mut(&params.task_id)?;
        let identity = Arc::new(ActiveRequestIdentity::new(
            &params.url,
            &params.run_meta.user_agent,
            &params.spec,
        ));
        entry.active_identity = Some(Arc::clone(&identity));
        Some(identity)
    }
}
