//! RSS 订阅与任务创建的衔接。

use super::DownloadManager;
use super::create::NewTaskSpec;
use crate::model::MAIN_QUEUE_ID;
use crate::protocol_proxy::DownloadProtocol;

/// [`DownloadManager::torrent_url_fetch_future`] 的参数；空串字段跟随全局设置。
#[derive(Debug, Clone, Default)]
pub struct TorrentUrlFetch {
    /// `.torrent` 的 HTTP(S) 地址。
    pub url: String,
    /// 请求 Cookie。
    pub cookies: String,
    /// 请求 Referer。
    pub referrer: String,
    /// 单次 User-Agent。
    pub user_agent: String,
    /// 单次代理。
    pub proxy_url: String,
    /// 目标队列，用于取队列级 User-Agent；空 = 内置主队列。
    pub queue_id: String,
}

impl DownloadManager {
    /// RSS 轮询节拍：派发站点名额允许的到期订阅。
    ///
    /// 与 [`Self::tick_queue_schedules`] 同款——宿主只提供节拍，判定与派发
    /// 全在引擎内；抓取本身不在 actor 上跑，本方法立即返回。
    pub fn tick_rss_sources(&mut self) {
        if self.rss_categories.is_none() {
            return;
        }
        self.rss.tick(
            crate::rss::unix_now(),
            &self.proxy_config,
            &self.global_user_agent,
        );
    }

    /// 抓取用户直接给出的 `.torrent` 链接，供宿主随后以 `torrent_file_bytes` 建 BT 任务。
    ///
    /// 请求身份与普通 HTTP 任务一致：站点凭据、站点请求头与站点 UA 规则都参与，否则原本能
    /// 下载到种子文件的登录站点改走 BT 后反而 401。返回的 future 在 actor 之外 `await`。
    pub async fn torrent_url_fetch_future(
        &self,
        request: TorrentUrlFetch,
    ) -> impl Future<Output = Result<Vec<u8>, String>> + Send + use<> {
        self.proxy_config
            .warm_system_proxy(&request.proxy_url)
            .await;
        let mut spec = crate::request_spec::RequestSpec {
            cookies: request.cookies,
            referrer: request.referrer,
            explicit_user_agent: !request.user_agent.trim().is_empty(),
            site_request_headers: self.site_request_headers.clone(),
            ..crate::request_spec::RequestSpec::empty_get()
        };
        if !spec.explicit_user_agent {
            spec.site_user_agent_rules = self.site_user_agent_rules.clone();
        }
        self.apply_site_auth(
            &mut super::egress::SiteAuthSession::default(),
            &request.url,
            &mut spec.extra_headers,
            "",
            "",
            false,
        )
        .await;
        let queue_id = if request.queue_id.is_empty() {
            MAIN_QUEUE_ID
        } else {
            &request.queue_id
        };
        let user_agent = self.resolved_task_ua(&request.user_agent, queue_id);
        let fixed_proxy = self
            .protocol_proxies
            .route(DownloadProtocol::Http)
            .map_err(|error| error.to_string());
        crate::rss::torrent_fetch_future(
            request.url,
            user_agent,
            &request.proxy_url,
            fixed_proxy,
            spec,
            &self.proxy_config,
        )
    }

    /// 新建订阅并请求首轮抓取，返回新订阅 ID（`url` 为空时 `None`）。
    ///
    /// 光靠 `last_fetch_at = 0` 等下一次 tick 不够：节拍是分钟级的，用户点完
    /// 「订阅」看到的是一条空列表，只能自己再按一次「立即抓取」。订阅这个动作
    /// 本身就是「我要这个源的内容」，抓取必须同步跟上。
    ///
    /// 所有入口（daemon RPC / REST / MCP / CLI）都应走这里而不是
    /// `rss.create_source`——后者只落库，代理与 UA 也不在 `RssManager` 手上。
    pub async fn create_rss_source(
        &mut self,
        source: crate::model::RssSourceInfo,
        synced_position: Option<i32>,
    ) -> Option<String> {
        let enabled = source.enabled;
        let id = self.rss.create_source(source, synced_position).await?;
        if enabled {
            self.schedule_rss_refresh(&id);
        }
        Some(id)
    }

    /// Schedule a source change without bypassing the agent's category bootstrap.
    pub fn schedule_rss_refresh(&mut self, source_id: &str) {
        self.rss.queue_automatic_refresh(source_id);
        self.tick_rss_sources();
    }

    /// 请求抓取一个订阅（「立即刷新」）。已在抓取中或排队时视为成功（幂等，
    /// [`crate::rss::RssRefreshOutcome::AlreadyRunning`]），只有订阅不存在才是
    /// [`crate::rss::RssRefreshOutcome::NotFound`]。
    pub fn refresh_rss_source(&mut self, source_id: &str) -> crate::rss::RssRefreshOutcome {
        let (proxy, ua) = (self.proxy_config.clone(), self.global_user_agent.clone());
        self.rss.refresh_now(source_id, &proxy, &ua)
    }

    /// 只读验证一个订阅地址（新建订阅向导）。结果经 RSS 回流通道返回。
    /// `provider_id` 为空按内置 RSS 处理，其余走插件订阅 provider。
    #[allow(clippy::too_many_arguments)]
    pub fn validate_rss_feed(
        &self,
        request_id: String,
        provider_id: String,
        provider_config: String,
        url: String,
        cookies: String,
        user_agent: String,
        proxy_url: String,
    ) {
        let (proxy, ua) = (self.proxy_config.clone(), self.global_user_agent.clone());
        self.rss.validate(
            request_id,
            provider_id,
            provider_config,
            url,
            cookies,
            user_agent,
            proxy_url,
            &proxy,
            &ua,
        );
    }

    /// 只读验证的**请求-应答**变体（REST `POST /api/v1/rss/validate`、CLI）。
    ///
    /// 返回一个可在 actor 之外 `await` 的 future——调用方拿到它后立刻
    /// [`tokio::spawn`] 并等 oneshot，actor 本身不会被网络 IO 阻塞
    /// （与 `spawn_resolve_preview` 的先例同款）。
    #[allow(clippy::too_many_arguments)]
    pub fn rss_validate_future(
        &self,
        discovery: crate::rss::Discovery,
        provider_id: String,
        provider_config: String,
        url: String,
        cookies: String,
        user_agent: String,
        proxy_url: String,
    ) -> impl Future<Output = crate::rss::RssValidateOutcome> + Send + use<> {
        let (proxy, ua) = (self.proxy_config.clone(), self.global_user_agent.clone());
        self.rss.validate_future(
            String::new(),
            discovery,
            provider_id,
            provider_config,
            url,
            cookies,
            user_agent,
            proxy_url,
            &proxy,
            &ua,
        )
    }

    /// RSS off-actor 回流的唯一入口（宿主 actor 的 `rss_rx` 分支调用）。
    ///
    /// 抓取结果先经 `RssManager` 完成去重/过滤/落库，再把「应下载」的条目
    /// 逐条走 [`Self::create_task`]——任务创建的唯一收敛点不因 RSS 而分叉。
    pub async fn on_rss_event(&mut self, event: crate::rss::RssEvent) {
        let outcome = match event {
            crate::rss::RssEvent::Validated(v) => {
                self.rss.emit_validated(*v);
                return;
            }
            crate::rss::RssEvent::TorrentReady(mut t) => {
                let reply = t.reply.take();
                let accepted = self.on_rss_torrent_ready(*t).await;
                if let Some(reply) = reply
                    && reply.send(usize::from(accepted)).is_err()
                {
                    tracing::debug!("RSS torrent caller disconnected");
                }
                return;
            }
            crate::rss::RssEvent::FolderReady {
                batch,
                reply,
                permit,
                pending,
            } => {
                let accepted = self.finish_folder_batch(*batch).await;
                drop(pending);
                drop(permit);
                if let Some(reply) = reply
                    && reply.send(accepted).is_err()
                {
                    tracing::debug!("RSS folder caller disconnected");
                }
                return;
            }
            crate::rss::RssEvent::Fetched(f) => *f,
        };
        let source_id = outcome.source_id.clone();
        let plans = self.rss.apply_fetch(outcome).await;
        self.tick_rss_sources();
        if plans.is_empty() {
            return;
        }
        let remote = self.rss.source(&source_id).is_some_and(|source| {
            crate::subscription_local::is_local(&source.provider_id)
                && source.provider_id != crate::subscription_local::FOLDER
        });
        let notified = self.create_rss_tasks(plans).await;
        if remote || !notified.is_empty() {
            // 条目状态刚被改写为「已下载」，重播一次条目流让 UI 立即反映，
            // 并把合批通知标题挂在同一条事件上（宿主弹一条通知，不是 N 条）。
            self.rss.broadcast_items(&source_id, notified).await;
        }
        // 不论是否通知都重读一次未读计数：无变化的后续拉取只推内存镜像，
        // 这里不刷新的话 badge 会一直计入已转为下载的条目。
        self.rss.broadcast_sources().await;
    }

    /// 手动下载一个 RSS 条目（「仍要下载」/「补下」，绕过规则与剧集去重）。
    /// 手动下载不受种子抓取退避限制，并清零该条目累积的失败计数。
    pub async fn download_rss_item(&mut self, source_id: &str, guid: &str) {
        let _receipts = self.download_rss_items(source_id, &[guid.to_owned()]).await;
    }

    /// Callers must wait for deferred acknowledgements outside the actor.
    pub async fn download_rss_items(
        &mut self,
        source_id: &str,
        guids: &[String],
    ) -> (usize, Vec<tokio::sync::oneshot::Receiver<usize>>) {
        let mut pending = Vec::new();
        let Some(source) = self.rss.source(source_id).cloned() else {
            return (0, pending);
        };
        let mut accepted = 0;
        let mut folder = Vec::new();
        for guid in guids {
            let Ok(Some(item)) = self.db.rss_item(source_id, guid).await else {
                continue;
            };
            let plan = crate::rss::plan_for(&source, &item);
            // 归档条目来自以前的 RSS 地址，订阅现在换成目录也按普通链接下载。
            let directory = !crate::rss::is_archived(guid)
                && crate::subscription_local::is_local(&source.provider_id);
            if directory && source.provider_id == crate::subscription_local::FOLDER {
                folder.push(plan);
            } else if directory {
                accepted += usize::from(self.commit_subscription(&source, &plan, None).await);
            } else if plan.is_torrent_file() {
                let (tx, rx) = tokio::sync::oneshot::channel();
                self.rss.spawn_torrent_fetch(
                    Box::new(plan),
                    &self.proxy_config,
                    &self.global_user_agent,
                    Some((item.status, item.task_id, tx)),
                );
                pending.push(rx);
            } else {
                accepted += usize::from(self.create_feed_task(&plan).await);
            }
        }
        if !folder.is_empty() {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.rss.prepare_folder(source, folder, Some(tx));
            pending.push(rx);
        }
        if accepted > 0 {
            self.rss.broadcast_items(source_id, Vec::new()).await;
            self.rss.broadcast_sources().await;
        }
        (accepted, pending)
    }

    /// 按建任务指令批量创建任务，返回需要进通知的条目标题。
    ///
    /// `.torrent` 条目在这里**不直接建任务**：先 off-actor 抓种子字节，等
    /// `TorrentReady` 回流再建，因此不计入本次返回的通知标题（通知随第二段
    /// 单独发出）。
    pub(super) async fn create_rss_tasks(
        &mut self,
        plans: Vec<crate::rss::RssDownloadPlan>,
    ) -> Vec<String> {
        let mut notify_titles = Vec::new();
        let (proxy, ua) = (self.proxy_config.clone(), self.global_user_agent.clone());
        if let Some(source) = plans
            .first()
            .and_then(|p| self.rss.source(&p.source_id))
            .filter(|s| crate::subscription_local::is_local(&s.provider_id))
            .cloned()
        {
            if source.provider_id == crate::subscription_local::FOLDER {
                self.rss.prepare_folder(source, plans, None);
            } else {
                for plan in plans {
                    if self.commit_subscription(&source, &plan, None).await && plan.notify {
                        notify_titles.push(plan.title)
                    }
                }
            }
            return notify_titles;
        }
        for plan in plans {
            if plan.is_torrent_file() {
                self.rss
                    .spawn_torrent_fetch(Box::new(plan), &proxy, &ua, None);
                continue;
            }
            if self.create_feed_task(&plan).await && plan.notify {
                notify_titles.push(plan.title);
            }
        }
        notify_titles
    }

    async fn create_feed_task(&mut self, plan: &crate::rss::RssDownloadPlan) -> bool {
        let spec = NewTaskSpec {
            url: plan.url.clone(),
            save_dir: self.resolve_rss_save_dir(&plan.save_dir, &plan.queue_id),
            cookies: plan.cookies.clone(),
            referrer: plan.referrer.clone(),
            resolver_item: plan.resolver_item.clone(),
            proxy_url: plan.proxy_url.clone(),
            user_agent: plan.user_agent.clone(),
            queue_id: plan.queue_id.clone(),
            start_paused: plan.start_paused,
            unattended_selection: true,
            category_route: self.rss_category_route(&plan.save_dir),
            ..Default::default()
        };
        self.finish_rss_task(plan, spec).await.is_some()
    }

    /// 建任务 + 打溯源指针 + 回写条目状态（两条建任务路径的共同收尾）。
    pub(super) async fn finish_rss_task(
        &mut self,
        plan: &crate::rss::RssDownloadPlan,
        spec: NewTaskSpec,
    ) -> Option<String> {
        let (task_id, created) = self.create_single_task(spec, false, Some(plan)).await?;
        if created {
            self.rss
                .clear_item_backoff(&plan.source_id, &plan.guid)
                .await;
        } else {
            self.rss
                .mark_downloaded(&plan.source_id, &plan.guid, &task_id)
                .await;
        }
        // 补一次全量任务快照：`create_task` 只发单条 `TaskProgress`，而该事件
        // **不带 queue_id**——客户端「按进度新建任务」只能拿到一个 queue_id 为
        // 空的条目，于是新任务不属于任何队列、队列视图里根本看不见，得手动
        // 停/启队列触发全量刷新才归位。客户端自己发起的创建不受影响（它本来
        // 就知道队列），RSS 是引擎自发的，必须由引擎把归属补上。
        self.send_tasks_snapshot().await;
        Some(task_id)
    }

    /// 订阅未指定目录时使用宿主下发的分类路由；订阅自带目录属于显式目录，不参与分类与归档。
    pub(super) fn rss_category_route(
        &self,
        source_dir: &str,
    ) -> Option<crate::category_route::CategoryRoute> {
        if source_dir.is_empty() {
            self.rss_categories.clone()
        } else {
            None
        }
    }
}
