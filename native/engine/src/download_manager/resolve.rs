//! 插件解析：排程、回流、预览与变体选择。

#[cfg(feature = "plugins")]
use super::CANCELLED_ERROR_MESSAGE;
use super::DownloadManager;
#[cfg(feature = "plugins")]
use super::ForcedRoute;
#[cfg(feature = "plugins")]
use super::PendingFailureDiagnostic;
#[cfg(feature = "plugins")]
use super::QueuedTask;
#[cfg(feature = "plugins")]
use super::deletion::{BatchDeleteMode, remove_deleted_task_files};
#[cfg(feature = "plugins")]
use super::egress::SiteUserAgentRules;
#[cfg(feature = "plugins")]
use super::groups::manifest_item_to_info;
#[cfg(feature = "plugins")]
use super::is_bt_url;
#[cfg(feature = "plugins")]
use super::is_magnet;
#[cfg(feature = "plugins")]
use super::is_torrent_file_url;
#[cfg(feature = "plugins")]
use super::log_pending_task_failure;
#[cfg(feature = "plugins")]
use super::log_terminal_task_failure;
#[cfg(feature = "plugins")]
use super::panic_message;
#[cfg(feature = "plugins")]
use super::persist_task_failure;
#[cfg(feature = "plugins")]
use super::resolve_route;
#[cfg(feature = "plugins")]
use super::retry_state::AutoFailoverTarget;
#[cfg(feature = "plugins")]
use super::run_registry::NewRun;
use crate::events::EngineEvent;
#[cfg(feature = "plugins")]
use crate::events::PluginRetryEvent;
#[cfg(feature = "plugins")]
use crate::logger::log_info;
#[cfg(feature = "plugins")]
use crate::logger::log_warn;
use crate::model::MAIN_QUEUE_ID;
#[cfg(feature = "plugins")]
use crate::model::TaskInfo;
#[cfg(feature = "plugins")]
use crate::naming;
#[cfg(feature = "plugins")]
use crate::net_failure::requires_manual_resume;
#[cfg(feature = "plugins")]
use crate::plugin::call_egress::ResolveUserAgent;
#[cfg(feature = "plugins")]
use crate::protocol_proxy::ProtocolProxies;
#[cfg(feature = "plugins")]
use crate::selection::HostSelection;
#[cfg(feature = "plugins")]
use futures_util::FutureExt;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
#[cfg(feature = "plugins")]
use tokio::sync::mpsc;
use tokio::sync::oneshot;
#[cfg(feature = "plugins")]
use tokio::task::JoinHandle;
#[cfg(feature = "plugins")]
use tokio_util::sync::CancellationToken;

/// failed 阶段插件重试的独立额度（每个手动周期），不占用 `max_auto_retries`。
#[cfg(feature = "plugins")]
pub(super) const INTERCEPT_RETRY_LIMIT: u32 = 5;

/// 「解析插件不可用」fail-closed 任务的错误文案。
pub(super) const RESOLVER_UNAVAILABLE_MESSAGE: &str = "解析插件不可用";

/// 一个在途元数据探测占用的窗口名额；释放（含探测提前返回）时归还。
pub(super) struct ProbeSlot(Arc<AtomicUsize>);

/// [`DownloadManager::spawn_resolve_preview`] 的一次性结果，经 `oneshot`
/// 回传给调用方（actor 内 [`DownloadManager::begin_resolve_preview`] 转发为
/// [`crate::events::EngineEvent::ResolvePreviewReady`]；管理 API 宿主
/// 直接消费本结构的字段组装预解析响应）。
pub struct ResolvePreviewOutcome {
    pub name: String,
    pub items: Vec<crate::model::ManifestItemInfo>,
    pub archive_metadata: Option<crate::model::ArchiveMetadata>,
    /// 无错误时为空。
    pub error: String,
    /// 产出清单的插件 identity（`match_multi_resolver` 的选择）；无清单时为空。
    /// 客户端据此建组，把成员绑定到同一个插件，保证预览与实际下载同源。
    pub plugin_id: String,
}

/// off-actor resolve 的种类（start 或 resume 侧再入）。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Copy)]
pub enum ResolveKind {
    Start,
    Resume,
}

/// 起跑前（off-actor resolve worker）是否要为任务重新选择 resolver 插件。
///
/// 绑定为空串的任务（`忽略插件重试` 逃生舱的结果）不会走到这里：无绑定即不 resolve，
/// 也就绝不会被自动重新绑定。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResolverReselect {
    /// 沿用已绑定插件。
    No,
    /// 多插件冲突待选（`resolver_choice_pending`）：无条件定案。
    Pending,
    /// 从未起跑（无落盘进度、无 `resolver_item`）的任务：若已绑定插件不再命中
    /// （被禁用 / 待授权 / 熔断 / 规则不再匹配）而其它插件命中，则按当前路由重新选择；
    /// 无其它候选时仍 fail-closed。有进度的任务不属此类——中途换 resolver 可能写坏文件。
    IfSuperseded,
}

/// off-actor resolve 的回流结果。worker 无条件发送（含 panic 归一），交
/// `on_resolve_ready` 兜底，杜绝 pending_resolve/active_tasks 泄漏。
///
/// `generation` = 发起本次 resolve 时占位 `ActiveRun` 的 generation。回流时与
/// 当前 pending 条目的世代比对：不一致即 stale（resolve 窗口内发生过
/// pause/cancel/resume，本 outcome 已被新世代取代），一律丢弃。
#[cfg(feature = "plugins")]
pub struct ResolveOutcome {
    pub task_id: String,
    pub identity: String,
    pub kind: ResolveKind,
    pub generation: u64,
    pub result: Result<Option<crate::plugin::ResolveResult>, crate::plugin::PluginError>,
    /// 用户关闭变体 / 插件选择框 → 以该原因取消任务（而非回退默认项）。
    pub cancelled: Option<crate::plugin::CancelReason>,
    /// 解析的源链接（出口计划的匹配对象）。
    pub subject_url: String,
    /// 出口计划执行结果：换过路的路径与产出结果的一步。
    pub egress: crate::plugin::call_egress::EgressOutcome,
    pub(super) protocol_overrides: Arc<ProtocolProxies>,
}

/// 解析成功后交给起跑的出口（见 `DownloadManager::resolved_egress`）。
#[cfg(feature = "plugins")]
#[derive(Clone)]
pub(super) struct ResolvedEgress {
    /// 下载按它匹配站点规则 / 做 Auto 决策（解析产物再由 `rule_route::apply` 重匹配）。
    pub(super) subject_url: String,
    /// Auto 计划下解析所用的路径：下载只走这一条。
    pub(super) pin: Option<ForcedRoute>,
    pub(super) protocol_overrides: Arc<ProtocolProxies>,
    pub(super) site_user_agent_rules: SiteUserAgentRules,
}

/// resolve 等待中的任务状态。Start 携 `QueuedTask`（再入覆盖 res 后分派）；
/// Resume 为标记（do_resume_task 从 DB 重读）。`generation` 与占位/outcome 同源，
/// 用于识别并丢弃被取代的 stale outcome（见 [`ResolveOutcome`]）。
#[cfg(feature = "plugins")]
pub(super) enum PendingResolve {
    Start {
        queued: Box<QueuedTask>,
        generation: u64,
        site_user_agent_rules: SiteUserAgentRules,
    },
    Resume {
        generation: u64,
        site_user_agent_rules: SiteUserAgentRules,
    },
}

/// 多变体收敛（resolve worker 内、off-actor）：经 `HostSelection` 让用户选择，
/// 选中变体的非空字段覆盖顶层字段。单变体跳过弹框；超时/免打扰/headless 回退
/// `default_variant_index`（越界按 0）。
#[cfg(feature = "plugins")]
pub(super) async fn collapse_resolve_variants(
    task_id: &str,
    res: &mut crate::plugin::ResolveResult,
    selector: &dyn HostSelection,
    track_choice: bool,
) -> Result<Option<resolve_route::VariantChoice>, ()> {
    const VARIANT_SELECTION_TIMEOUT_SECS: u64 = 60;
    let variants = std::mem::take(&mut res.variants);
    let default_idx = if (res.default_variant_index as usize) < variants.len() {
        res.default_variant_index
    } else {
        0
    };
    let idx = if variants.len() <= 1 {
        0
    } else {
        let options: Vec<crate::model::ResolveVariantOption> = variants
            .iter()
            .enumerate()
            .map(|(i, v)| crate::model::ResolveVariantOption {
                index: i as i32,
                label: v.label.clone(),
                container: v.container.clone(),
                bandwidth: v.bandwidth,
                width: v.width,
                height: v.height,
                total_bytes: v.total_bytes.unwrap_or(0),
            })
            .collect();
        let outcome = selector
            .select_resolve_variant(
                task_id,
                &options,
                default_idx,
                std::time::Duration::from_secs(VARIANT_SELECTION_TIMEOUT_SECS),
            )
            .await;
        log_info!(
            "[plugin-resolve] task {} variant selection outcome: {:?}",
            task_id,
            outcome
        );
        let chosen = outcome.into_inner();
        // -1 = 用户在弹窗点关闭/取消 → 取消任务（不收敛、不回退默认）。
        if chosen < 0 {
            return Err(());
        }
        if (chosen as usize) < variants.len() {
            chosen
        } else {
            default_idx
        }
    };
    Ok(apply_resolved_variant(res, variants, idx, track_choice))
}

/// 把选中变体的非空字段覆盖到顶层（url/audioUrl/fileName/totalBytes）。
/// [`collapse_resolve_variants`]（用户选择）与
/// [`collapse_resolve_variants_silent`]（二段静默收敛）共用。
#[cfg(feature = "plugins")]
pub(super) fn apply_chosen_variant(
    res: &mut crate::plugin::ResolveResult,
    variants: Vec<crate::plugin::ResolveVariant>,
    idx: i32,
) {
    if let Some(v) = variants.into_iter().nth(idx.max(0) as usize) {
        res.url = v.url;
        if v.audio_url.is_some() {
            res.audio_url = v.audio_url;
        }
        if v.file_name.is_some() {
            res.file_name = v.file_name;
        }
        if v.total_bytes.is_some() {
            res.total_bytes = v.total_bytes;
        }
    }
}

/// 二段解析（[`crate::plugin::ResolveRequest::resolver_item`] 非空）场景的
/// 静默变体收敛：不经 [`HostSelection`]，直接取 `default_variant_index`
/// （越界按 0）——绝不为 N 个裂变子任务弹 N 个选择框（A1 契约）。
#[cfg(feature = "plugins")]
pub(super) fn collapse_resolve_variants_silent(
    res: &mut crate::plugin::ResolveResult,
    track_choice: bool,
) -> Option<resolve_route::VariantChoice> {
    let variants = std::mem::take(&mut res.variants);
    let idx = if (res.default_variant_index as usize) < variants.len() {
        res.default_variant_index
    } else {
        0
    };
    apply_resolved_variant(res, variants, idx, track_choice)
}

#[cfg(feature = "plugins")]
pub(super) fn apply_resolved_variant(
    res: &mut crate::plugin::ResolveResult,
    variants: Vec<crate::plugin::ResolveVariant>,
    idx: i32,
    track_choice: bool,
) -> Option<resolve_route::VariantChoice> {
    let choice = if track_choice {
        resolve_route::VariantChoice::new(&variants, idx as usize)
    } else {
        None
    };
    apply_chosen_variant(res, variants, idx);
    choice
}

/// 清单 item 的解析标识拼接：无规格 = `<itemId>`；有规格 = `<itemId>@<variantId>`
/// （引擎自动取首个规格——初段清单无 default 语义）。两个 id 均为插件自定义
/// token，引擎本身不解释语义（D5 契约）。
#[cfg(feature = "plugins")]
pub(super) fn manifest_item_resolver_token(item: &crate::plugin::ManifestItem) -> String {
    match item.variants.first() {
        Some(v) => format!("{}@{}", item.id, v.id),
        None => item.id.clone(),
    }
}

/// 把 resolve 结果应用到 QueuedTask（再入前）。非 ephemeral 保持
/// `hint_file_size=0`，正常 probe 取得供 resume 后验校验的 validator；
/// ephemeral 走 skip-probe hint 路径。
#[cfg(feature = "plugins")]
pub(super) fn apply_resolve_to_queued(queued: &mut QueuedTask, res: crate::plugin::ResolveResult) {
    if !res.url.is_empty() {
        queued.url = res.url;
    }
    if let Some(name) = res.file_name
        && !name.is_empty()
    {
        queued.file_name = name;
    }
    if res.extra_headers.is_some() || res.request.is_some() {
        let patch = crate::intercept::RequestPatch {
            replace_headers: res.extra_headers,
            ..res.request.unwrap_or_default()
        };
        queued.resolver_patch = Some((queued.resolver_plugin_id.clone(), patch));
    }
    // 显式空串 = 本次结果没有音轨（插件按档位切换到「仅音频」或单文件时以此清掉
    // 上一次的音轨），不能让 `Some("")` 把任务当成轨对交给 DASH 下载器。
    if let Some(audio) = res.audio_url {
        queued.audio_url = (!audio.is_empty()).then_some(audio);
    }
    // ephemeral（一次性/签名直链）→ 跳过 probe：知大小走 hint，未知走 -1；
    // 否则正常 probe。
    queued.hint_file_size = if res.ephemeral {
        match res.total_bytes {
            Some(n) if n > 0 => n,
            _ => -1,
        }
    } else {
        0
    };
    queued.range_supported = res.range_supported;
}

// Normal hooks have a 5s budget. Several callbacks (or a long-running
// authorized hook) can exceed this deadline; it is diagnostic only.
#[cfg(feature = "plugins")]
pub(super) const PLUGIN_FAILURE_DIAGNOSTIC_DELAY: std::time::Duration =
    std::time::Duration::from_secs(10);

impl ProbeSlot {
    pub(super) fn acquire(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(counter))
    }
}

impl Drop for ProbeSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl ResolvePreviewOutcome {
    /// 插件未返回清单 / 未命中 `multi` resolver / `plugins` feature 关闭时
    /// 的空结果。
    fn empty() -> Self {
        Self {
            name: String::new(),
            items: Vec::new(),
            archive_metadata: None,
            error: String::new(),
            plugin_id: String::new(),
        }
    }

    /// 插件调用失败（`panic` 或 `PluginError`）时的错误结果。
    fn failed(error: String) -> Self {
        Self {
            name: String::new(),
            items: Vec::new(),
            error,
            archive_metadata: None,
            plugin_id: String::new(),
        }
    }
}

#[cfg(feature = "plugins")]
impl PendingResolve {
    fn generation(&self) -> u64 {
        match self {
            Self::Start { generation, .. } | Self::Resume { generation, .. } => *generation,
        }
    }

    fn site_user_agent_rules(&self) -> &SiteUserAgentRules {
        match self {
            Self::Start {
                site_user_agent_rules,
                ..
            }
            | Self::Resume {
                site_user_agent_rules,
                ..
            } => site_user_agent_rules,
        }
    }
}

impl DownloadManager {
    // ===================================================================
    // 插件系统（off-actor 惰性 resolve / 通知 / 命令式重试）
    // 仅 `plugins` feature 下编译；feature 关时下载主链路零变化。
    // ===================================================================

    /// 注入插件管理器与其网络出口（Engine::new 构造后调用）。
    #[cfg(feature = "plugins")]
    pub fn install_plugin_manager(
        &mut self,
        pm: Arc<crate::plugin::PluginManager>,
        bridge: Arc<crate::plugin::bridge::EngineBridge>,
    ) {
        pm.attach_egress_source(Arc::clone(&bridge));
        self.plugin_manager = Some(pm);
        self.plugin_bridge = Some(bridge);
    }

    /// 获取插件管理器（供宿主管理接口读操作 + 集成测试）。
    #[cfg(feature = "plugins")]
    pub fn plugin_manager(&self) -> Option<Arc<crate::plugin::PluginManager>> {
        self.plugin_manager.clone()
    }

    /// 暴露 plugin_retry_tx 供 bridge 构造（onError 命令式重试意图通道）。
    #[cfg(feature = "plugins")]
    pub fn plugin_retry_sender(&self) -> mpsc::UnboundedSender<PluginRetryEvent> {
        self.plugin_retry_tx.clone()
    }

    /// 交出 resolve 回流接收端给 actor loop。
    #[cfg(feature = "plugins")]
    pub(crate) fn take_resolve_rx(&mut self) -> Option<mpsc::UnboundedReceiver<ResolveOutcome>> {
        self.resolve_rx.take()
    }

    /// 交出 plugin_retry 接收端给 actor loop。
    #[cfg(feature = "plugins")]
    pub(crate) fn take_plugin_retry_rx(
        &mut self,
    ) -> Option<mpsc::UnboundedReceiver<PluginRetryEvent>> {
        self.plugin_retry_rx.take()
    }

    /// 建任务时的 resolver 绑定：`(插件 ID, 是否待多插件选择, 是否 fail-closed 建档)`。
    ///
    /// - `explicit` 非空（任务组成员：预览时产出清单的插件）：**无论该插件当前是否可用都绑定
    ///   它**，绝不回退到其它插件。不可用（未启用 / 待授权 / 已卸载 / 无 resolver）时第三项为
    ///   `true`：任务带着绑定以 status=4 落库，等插件恢复后手动恢复即经该插件正常解析，
    ///   期间恢复则由 resolve 的常规错误 fail-closed；
    /// - 其余情形见 [`Self::plugin_auto_resolver`]。
    #[cfg(feature = "plugins")]
    pub(super) async fn plugin_bind_resolver(
        &self,
        url: &str,
        explicit: &str,
        group_id: &str,
        resolver_item: &str,
    ) -> (String, bool, bool) {
        let Some(pm) = &self.plugin_manager else {
            return (String::new(), false, false);
        };
        if !explicit.is_empty() {
            let available = pm.resolver_available(explicit).await;
            if !available {
                log_info!(
                    "[manager] group resolver {explicit} is not available, members fail closed"
                );
            }
            return (explicit.to_owned(), false, !available);
        }
        let group_member = !group_id.is_empty() && !resolver_item.is_empty();
        let (identity, pending) = self.plugin_auto_resolver(url, group_member).await;
        (identity, pending, false)
    }

    #[cfg(not(feature = "plugins"))]
    pub(super) async fn plugin_bind_resolver(
        &self,
        _url: &str,
        _explicit: &str,
        _group_id: &str,
        _resolver_item: &str,
    ) -> (String, bool, bool) {
        (String::new(), false, false)
    }

    /// 没有显式绑定时的自动路由：任务组成员按预览同款规则 `match_multi_resolver`（保证
    /// 成员与清单同源），其余任务（含 RSS 二段解析条目）按 `route_resolver`。无命中为空串。
    #[cfg(feature = "plugins")]
    pub(super) async fn plugin_auto_resolver(
        &self,
        url: &str,
        group_member: bool,
    ) -> (String, bool) {
        let Some(pm) = &self.plugin_manager else {
            return (String::new(), false);
        };
        if group_member {
            return (
                pm.match_multi_resolver(url).await.unwrap_or_default(),
                false,
            );
        }
        pm.route_resolver(url).await.map_or_else(
            || (String::new(), false),
            |route| (route.identity, route.choice_pending),
        )
    }

    /// 二段解析任务（`resolver_item` 非空）的绑定为空（旧版 fail-closed 建档、卸载清绑定、
    /// 忽略插件重试遗留）：按创建时同一规则重新绑定并写库。返回绑定的插件；`None` = 没有
    /// 任何插件可用，调用方必须 fail-closed——二段任务的链接是分享页，绝不能直接下载。
    #[cfg(feature = "plugins")]
    pub(super) async fn rebind_second_stage(&self, task_id: &str) -> Option<String> {
        let task = match self.db.load_task_by_id(task_id).await {
            Ok(Some(task)) => task,
            Ok(None) => return None,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load task for second-stage rebind",
                    &error,
                );
                return None;
            }
        };
        let (identity, _) = self
            .plugin_auto_resolver(&task.url, !task.group_id.is_empty())
            .await;
        if identity.is_empty() {
            return None;
        }
        if let Err(error) = self.db.set_task_resolver(task_id, &identity).await {
            crate::logger::report_error("download-manager", "persist second-stage rebind", &error);
            return None;
        }
        log_info!("[manager] second-stage task {task_id} rebound to {identity}");
        Some(identity)
    }

    /// 二段解析任务无可用 resolver：以 status=4 + 「解析插件不可用」收尾，不发起下载。
    #[cfg(feature = "plugins")]
    pub(super) async fn fail_second_stage_unavailable(&self, task_id: &str) {
        log_info!("[manager] second-stage task {task_id} has no usable resolver, failing closed");
        persist_task_failure(
            task_id,
            RESOLVER_UNAVAILABLE_MESSAGE.to_string(),
            &self.db,
            &self.progress_tx,
        )
        .await;
        self.announce_failure(task_id).await;
    }

    /// 前置预解析（多文件清单，B2 契约）：off-actor、只读，不建任务、不写库。
    /// 薄封装：委托 [`Self::spawn_resolve_preview`] 拿到 oneshot receiver 后
    /// spawn 一个转发任务 await 结果并 emit [`EngineEvent::ResolvePreviewReady`]
    /// （语义与重构前一致；`plugins` feature 关闭时同样立即收到空 outcome，
    /// 宿主无需 `cfg` 分叉）。
    pub async fn begin_resolve_preview(
        &self,
        preview_id: String,
        url: String,
        cookies: String,
        referrer: String,
        user_agent: String,
        extra_headers: HashMap<String, String>,
    ) {
        let rx =
            self.spawn_resolve_preview(url.clone(), cookies, referrer, user_agent, extra_headers);
        let sink = self.sink.clone();
        tokio::spawn(async move {
            let outcome = rx.await.unwrap_or_else(|_| {
                ResolvePreviewOutcome::failed("resolve preview worker dropped".to_string())
            });
            sink.emit(EngineEvent::ResolvePreviewReady {
                preview_id,
                name: outcome.name,
                source_url: url,
                archive_metadata: outcome.archive_metadata,
                items: outcome.items,
                error: outcome.error,
            });
        });
    }

    /// 前置预解析核心（B2 契约，可复用）：无 `plugin_manager` / 未命中
    /// `multi` resolver → 立即发出空 outcome（不跑 resolve，避免解析昂贵的
    /// 单文件插件白跑一次）；命中则把
    /// [`crate::plugin::PluginManager::match_multi_resolver`] 与初段
    /// `resolve`（`resolver_item` 恒为空，`task_id` 传空串——尚无任务）整段
    /// 放到插件专用 runtime 上执行。本方法（`&self`，同步）立即返回
    /// receiver，不阻塞调用方 actor。
    #[cfg(feature = "plugins")]
    pub fn spawn_resolve_preview(
        &self,
        url: String,
        cookies: String,
        referrer: String,
        user_agent: String,
        extra_headers: HashMap<String, String>,
    ) -> oneshot::Receiver<ResolvePreviewOutcome> {
        let (tx, rx) = oneshot::channel();
        let Some(pm) = self.plugin_manager.clone() else {
            if tx.send(ResolvePreviewOutcome::empty()).is_err() {
                // 接收方随 actor/预览生命周期退出，不再需要此一次性通知。
                tracing::debug!("download-manager notification receiver closed");
            }
            return rx;
        };
        let (user_agent, policy) = self.plugin_resolve_user_agent(
            &url,
            &user_agent,
            &extra_headers,
            "",
            &self.site_user_agent_rules,
        );
        let handle = pm.runtime_handle();
        handle.spawn(async move {
            let Some(identity) = pm.match_multi_resolver(&url).await else {
                if tx.send(ResolvePreviewOutcome::empty()).is_err() {
                    // 接收方随 actor/预览生命周期退出，不再需要此一次性通知。
                    tracing::debug!("download-manager notification receiver closed");
                }
                return;
            };
            let req = crate::plugin::ResolveRequest {
                task_id: String::new(),
                url: url.clone(),
                auth_ref: String::new(),
                cookies,
                referrer,
                user_agent,
                extra_headers,
                resolver_item: String::new(),
            };
            let fut = std::panic::AssertUnwindSafe(async {
                let plan = pm.plan_for(&req.url, "").await;
                pm.resolve_scoped(&identity, req, plan, policy).await.0
            });
            let result = match fut.catch_unwind().await {
                Ok(r) => r,
                Err(panic) => Err(crate::plugin::PluginError::Runtime(panic_message(&panic))),
            };
            let outcome = match result {
                Ok(Some(res)) => match res.manifest {
                    Some(manifest) => ResolvePreviewOutcome {
                        archive_metadata: manifest.archive_metadata,
                        name: manifest.name,
                        items: manifest
                            .items
                            .into_iter()
                            .map(manifest_item_to_info)
                            .collect(),
                        error: String::new(),
                        plugin_id: identity,
                    },
                    None => ResolvePreviewOutcome::empty(),
                },
                Ok(None) => ResolvePreviewOutcome::empty(),
                Err(e) => ResolvePreviewOutcome::failed(e.to_string()),
            };
            if tx.send(outcome).is_err() {
                // 接收方随 actor/预览生命周期退出，不再需要此一次性通知。
                tracing::debug!("download-manager notification receiver closed");
            }
        });
        rx
    }

    /// `plugins` feature 关时的同签名占位：立即完成一个空 outcome。
    #[cfg(not(feature = "plugins"))]
    pub fn spawn_resolve_preview(
        &self,
        _url: String,
        _cookies: String,
        _referrer: String,
        _user_agent: String,
        _extra_headers: HashMap<String, String>,
    ) -> oneshot::Receiver<ResolvePreviewOutcome> {
        let (tx, rx) = oneshot::channel();
        if tx.send(ResolvePreviewOutcome::empty()).is_err() {
            tracing::debug!("resolve preview receiver closed");
        }
        rx
    }

    /// 提交前把链接解析成最终单个来源（`daemon.plugin.resolveSource`，见
    /// [`crate::plugin::resolve_source`]）：off-actor、只读，不建任务、不写库。没有插件管理器时
    /// 立即给出 `Unmatched`。本方法立即返回 receiver，不阻塞调用方 actor。
    #[cfg(feature = "plugins")]
    pub fn spawn_resolve_source(
        &self,
        request: crate::plugin::resolve_source::SourceResolveRequest,
    ) -> oneshot::Receiver<crate::plugin::resolve_source::SourceResolveOutcome> {
        let (tx, rx) = oneshot::channel();
        let Some(pm) = self.plugin_manager.clone() else {
            if tx
                .send(crate::plugin::resolve_source::SourceResolveOutcome::Unmatched)
                .is_err()
            {
                tracing::debug!("resolve source receiver closed");
            }
            return rx;
        };
        let handle = pm.runtime_handle();
        handle.spawn(async move {
            let outcome = crate::plugin::resolve_source::resolve_source(pm, request).await;
            if tx.send(outcome).is_err() {
                tracing::debug!("resolve source receiver closed");
            }
        });
        rx
    }

    /// off-actor resolve worker：在插件专用 runtime 上 spawn（禁裸 tokio::spawn），
    /// panic 隔离，无条件回流（交 on_resolve_ready 兜底）。
    #[allow(clippy::too_many_arguments)]
    #[cfg(feature = "plugins")]
    fn spawn_resolve_worker(
        &self,
        task_id: String,
        identity: String,
        req: crate::plugin::ResolveRequest,
        policy: Option<Arc<ResolveUserAgent>>,
        routing: (
            Result<crate::plugin::call_egress::EgressPlan, crate::plugin::PluginError>,
            resolve_route::ResolverRoutes,
        ),
        kind: ResolveKind,
        generation: u64,
        unattended: bool,
        reselect: ResolverReselect,
        cancel: CancellationToken,
    ) {
        let Some(pm) = self.plugin_manager.clone() else {
            return;
        };
        let tx = self.resolve_tx.clone();
        let handle = pm.runtime_handle();
        let selector = self.selector.clone();
        let second_stage = !req.resolver_item.is_empty();
        let subject_url = req.url.clone();
        let (plan, routes) = routing;
        let db = self.db.clone();
        handle.spawn(async move {
            let mut identity = identity;
            // 多插件冲突待选：首次 resolve 前定案（站点默认 / 无人值守回退 / 询问用户），
            // 写回任务绑定后再用选中的插件解析。二段解析沿用母任务插件，绝不询问。
            let reselect_now = !second_stage
                && match reselect {
                    ResolverReselect::No => false,
                    ResolverReselect::Pending => true,
                    ResolverReselect::IfSuperseded => {
                        pm.bound_resolver_superseded(&req.url, &identity).await
                    }
                };
            if reselect_now {
                let choice = tokio::select! {
                    c = pm.choose_task_resolver(
                        &task_id,
                        &req.url,
                        &identity,
                        unattended,
                        selector.as_ref(),
                    ) => c,
                    _ = cancel.cancelled() => return,
                };
                match choice {
                    Ok(crate::plugin::routing::ResolverChoice::Use(chosen)) => identity = chosen,
                    Ok(crate::plugin::routing::ResolverChoice::Cancelled) => {
                        if tx
                            .send(ResolveOutcome {
                                task_id,
                                identity,
                                kind,
                                generation,
                                result: Ok(None),
                                protocol_overrides: routes.overrides,
                                cancelled: Some(crate::plugin::CancelReason::UserCancelled),
                                subject_url,
                                egress: crate::plugin::call_egress::EgressOutcome::default(),
                            })
                            .is_err()
                        {
                            tracing::debug!("download-manager notification receiver closed");
                        }
                        return;
                    }
                    Err(error) => {
                        if tx
                            .send(ResolveOutcome {
                                task_id,
                                identity,
                                kind,
                                generation,
                                result: Err(error),
                                protocol_overrides: routes.overrides,
                                cancelled: None,
                                subject_url,
                                egress: crate::plugin::call_egress::EgressOutcome::default(),
                            })
                            .is_err()
                        {
                            tracing::debug!("download-manager notification receiver closed");
                        }
                        return;
                    }
                }
            }
            // 同一占位 / 世代 / 取消令牌下按出口计划逐步解析：Auto 断在网络层时换路重跑，
            // 窗口内暂停 / 取消 / 删除照常丢弃整个 future。选择框只在成功后出现，重跑不重复询问。
            let retry_request = routes.may_retry().then(|| req.clone());
            let (mut result, mut egress) = tokio::select! {
                r = resolve_route::attempt(&pm, &identity, req, plan, policy.clone()) => r,
                _ = cancel.cancelled() => return,
            };
            // 多变体收敛：在 off-actor worker 内 await 用户选择（不阻塞 actor），
            // 收敛为单一直链后再回流。stale 场景由 on_resolve_ready 世代守卫兜底。
            // 用户关闭选择框时回流取消，不切换出口。
            // 二段解析（resolver_item 非空）与无人值守任务（tasks.unattended，
            // RSS/免打扰接管）绝不弹选择框：静默取默认变体（引擎自动裂变场景
            // 不为 N 个子任务弹 N 个选择框，A1 契约）。
            let mut cancelled = None;
            let mut choice = None;
            if cancel.is_cancelled() {
                return;
            }
            if let Ok(Some(res)) = &mut result
                && (!res.variants.is_empty() || res.audio_url.is_some())
            {
                let container = crate::media_plan::OutputPlan::load(&db).await.container;
                resolve_route::align_output_container(res, &container);
            }
            if let Ok(Some(res)) = &mut result
                && !res.variants.is_empty()
            {
                if second_stage || unattended {
                    choice = collapse_resolve_variants_silent(res, retry_request.is_some());
                } else {
                    let selected = tokio::select! {
                        c = collapse_resolve_variants(&task_id, res, selector.as_ref(), retry_request.is_some()) => c,
                        _ = cancel.cancelled() => return,
                    };
                    match selected {
                        Ok(selected) => choice = selected,
                        Err(()) => {
                            cancelled = Some(crate::plugin::CancelReason::VariantSelectionCancelled);
                        }
                    }
                }
            }
            if cancelled.is_none()
                && let Some(req) = retry_request
                && let Ok(Some(res)) = &result
                && let Some(protocol) = routes.retry_protocol(&subject_url, res)
            {
                // The source link may not reveal the final downloader. Resolve it
                // once on the real protocol's exit before consuming a signed link.
                let (replacement, replacement_egress) = tokio::select! {
                    r = async {
                        let plan = routes.retry_plan(&subject_url, protocol).await;
                        resolve_route::attempt(&pm, &identity, req, plan, policy).await
                    } => r,
                    _ = cancel.cancelled() => return,
                };
                let container = crate::media_plan::OutputPlan::load(&db).await.container;
                result = replacement.and_then(|mut res| {
                    if let Some(res) = &mut res {
                        resolve_route::align_output_container(res, &container);
                    }
                    resolve_route::accept_retry(
                        &subject_url, res, choice.as_ref(), protocol, &routes.overrides,
                    )
                });
                egress = replacement_egress;
            }
            if tx
                .send(ResolveOutcome {
                    task_id,
                    identity,
                    kind,
                    generation,
                    result,
                    cancelled,
                    subject_url,
                    egress,
                    protocol_overrides: routes.overrides,
                })
                .is_err()
            {
                // 接收方随 actor/预览生命周期退出，不再需要此一次性通知。
                tracing::debug!("download-manager notification receiver closed");
            }
        });
    }

    /// resolve 回流再入（actor 上下文）。收尾后兜底结束已离场优先任务的 Boost
    /// （解析失败 / 裂变 / 选择取消都会让任务离开在途集合）。
    #[cfg(feature = "plugins")]
    pub async fn on_resolve_ready(&mut self, out: ResolveOutcome) {
        self.handle_resolve_ready(out).await;
        self.reconcile_priority().await;
        self.sync_queue_occupancy();
    }

    /// 任务解析的出口计划（actor 上调用；System / Auto 系统候选检测同 `auto_route_decision`
    /// 在 actor 上进行）。已排程的一次性备用链路作为首步，本周期断过的路径不再排为换路目标。
    /// 新一轮解析开始即作废上一轮交给起跑的出口（清单裂变后的二段解析等）。
    #[cfg(feature = "plugins")]
    fn resolve_egress_plan(
        &mut self,
        task_id: &str,
        source_url: &str,
        proxy_url: &str,
        has_audio: bool,
    ) -> (
        Result<crate::plugin::call_egress::EgressPlan, crate::plugin::PluginError>,
        resolve_route::ResolverRoutes,
    ) {
        self.resolved_egress.remove(task_id);
        let forced = self.retry.failover(task_id).map(AutoFailoverTarget::route);
        let tried = self.retry.tried_routes(task_id);
        resolve_route::ResolverRoutes::new(
            &self.proxy_config,
            self.protocol_proxies.clone(),
            source_url,
            crate::plugin::call_egress::PlanTask {
                proxy_url,
                forced,
                tried: &tried,
            },
            has_audio,
        )
    }

    /// 解析回流（已过世代守卫）：断在网络层的路径计入本周期备用链路尝试；成功时记下
    /// 交给起跑的出口，失败 / 取消时清掉——每次解析回流覆盖，绝不沿用上一次。
    #[cfg(feature = "plugins")]
    fn absorb_resolve_egress(&mut self, task_id: &str, out: &ResolveOutcome) {
        if !out.egress.failed.is_empty() {
            let attempts = self.retry.attempted_mut(task_id);
            for route in &out.egress.failed {
                attempts.mark_route(*route);
            }
        }
        // 清单裂变不直接起跑（成员 / 改写后的任务各自再解析）：不留出口。
        let fission = matches!(&out.result, Ok(Some(res)) if res.manifest.is_some());
        if out.result.is_err() || out.cancelled.is_some() || fission {
            self.resolved_egress.remove(task_id);
            return;
        }
        let pin = out.egress.used.as_ref().and_then(|step| {
            step.route.map(|route| ForcedRoute {
                target: AutoFailoverTarget::from_route(route),
                label: step.label,
            })
        });
        self.resolved_egress.insert(
            task_id.to_string(),
            ResolvedEgress {
                subject_url: out.subject_url.clone(),
                pin,
                protocol_overrides: out.protocol_overrides.clone(),
                site_user_agent_rules: self
                    .pending_resolve
                    .get(task_id)
                    .and_then(|pending| pending.site_user_agent_rules().clone()),
            },
        );
    }

    /// 先复查 DB 生命周期，再按结果分派。
    #[cfg(feature = "plugins")]
    async fn handle_resolve_ready(&mut self, out: ResolveOutcome) {
        let task_id = out.task_id.clone();
        // 世代守卫：pending 条目必须与本 outcome 同世代才可再入。
        // - 用户在 resolve 窗口内 pause/cancel/delete 均经 clear_pending_resolve 移除条目
        //   （见 pause_task/cancel_task/delete_task）→ pending 为空，outcome stale；
        // - 窗口内 pause→resume 会插入**新世代**的 pending 条目 → 世代不等，旧 worker 的
        //   outcome stale（老实现按成员资格判定，会让旧 outcome 误消费新条目：Start outcome
        //   吞掉 Resume pending 导致 resume 丢失，或旧 Resume outcome 抢先消费新 Resume）。
        // 不能用 DB status 判定，因为 resume 天然从 paused(2)/error(4) 起步。
        // stale outcome 只允许清理「属于自己世代」的占位——active_tasks 里可能已是新世代
        // 的占位、甚至再入后的真实下载条目，绝不能触碰。
        let pending_gen = self
            .pending_resolve
            .get(&task_id)
            .map(PendingResolve::generation);
        if pending_gen != Some(out.generation) {
            if self
                .runs
                .active(&task_id)
                .is_some_and(|e| e.generation == out.generation)
            {
                self.runs.release(&task_id);
                self.drain_queue().await;
            }
            return;
        }
        self.absorb_resolve_egress(&task_id, &out);
        // 用户在变体 / 插件选择弹窗点关闭/取消 → 任务暂停（与「文件已存在」取消、BT 文件
        // 选择取消同一语义）：请求上下文都在库里，恢复时 begin_resolve_resume 重新解析并
        // 再次询问。放在世代守卫之后：确认本 outcome 拥有当前 pending 条目才动手。
        if let Some(reason) = out.cancelled {
            log_info!(
                "[plugin-resolve] task {} selection cancelled by user ({:?}), pausing task",
                task_id,
                reason
            );
            self.pause_after_selection_cancelled(&task_id, reason).await;
            return;
        }
        // 任务已从 DB 删除（兜底；delete_task 亦已清 pending_resolve）→ 放弃再入。
        let task = match self.db.load_task_by_id(&task_id).await {
            Ok(Some(t)) => t,
            Ok(None) => {
                self.pending_resolve.remove(&task_id);
                self.runs.release(&task_id);
                self.drain_queue().await;
                return;
            }
            Err(error) => {
                self.clear_pending_resolve(&task_id);
                self.fail_start(&task_id, format!("database error: {error}"), "", false)
                    .await;
                return;
            }
        };

        match out.result {
            Ok(mut applied) => {
                if let Some(metadata) = applied.as_ref().and_then(|result| {
                    result
                        .manifest
                        .as_ref()
                        .and_then(|manifest| manifest.archive_metadata.as_ref())
                        .or(result.archive_metadata.as_ref())
                }) && let Err(error) =
                    crate::category_route::persist_archive_metadata(&self.db, &task_id, metadata)
                        .await
                {
                    crate::logger::report_warning(
                        "download-manager",
                        "persist archive metadata",
                        &error,
                    );
                }
                // A page replay must never fan out into unrelated file downloads.
                let has_manifest = applied.as_ref().is_some_and(|r| r.manifest.is_some());
                if task.html_only && has_manifest {
                    self.clear_pending_resolve(&task_id);
                    self.runs.release(&task_id);
                    persist_task_failure(
                        &task_id,
                        crate::http_exchange::HTML_RESPONSE_CHANGED_MESSAGE.into(),
                        &self.db,
                        &self.progress_tx,
                    )
                    .await;
                    self.announce_failure(&task_id).await;
                    self.drain_queue().await;
                    return;
                }
                // A resolver may expand an ordinary download into a manifest.
                if has_manifest {
                    self.pending_resolve.remove(&task_id);
                    self.runs.release(&task_id);
                    if let Some(res) = applied {
                        self.apply_manifest_fission(task, out.identity, res).await;
                    }
                    return;
                }
                if let Some(res) = applied.as_mut()
                    && task.properties.name_explicit
                    && task.group_id.is_empty()
                    && !task.file_name.is_empty()
                {
                    // A request patch may contribute an extension, but never replace the stem.
                    let patch_name = res
                        .request
                        .as_mut()
                        .and_then(|request| request.file_name.take());
                    res.file_name = Some(
                        res.file_name
                            .as_deref()
                            .into_iter()
                            .chain(patch_name.as_deref())
                            .find_map(|name| {
                                naming::complete_extension_from_name(&task.file_name, name)
                            })
                            .unwrap_or(task.file_name),
                    );
                }
                let magnet = applied
                    .as_ref()
                    // BT 关着就下不了磁力：留着原地址、进度和插件绑定，之后还能重新解析。
                    .filter(|res| {
                        self.bt_config.enabled
                            && is_magnet(&res.url)
                            && !is_bt_url(&task.url)
                            && !task.html_only
                    })
                    .map(|res| res.url.clone());
                let adopted = match magnet {
                    Some(magnet) => match self.adopt_resolved_magnet(&task_id, &magnet).await {
                        Ok(adopted) => adopted,
                        Err(error) => {
                            self.clear_pending_resolve(&task_id);
                            self.fail_start(
                                &task_id,
                                format!("switch to resolved magnet: {error:#}"),
                                &task.queue_id,
                                false,
                            )
                            .await;
                            return;
                        }
                    },
                    None => false,
                };
                // Ok(Some) = 改写；Ok(None) = 放行（用原 url）。
                match out.kind {
                    ResolveKind::Start => {
                        if let Some(PendingResolve::Start { mut queued, .. }) =
                            self.pending_resolve.remove(&task_id)
                        {
                            // 解析期间任务可能已移到别的队列。
                            queued.queue_id.clone_from(&task.queue_id);
                            // 以实际解析的插件为准（起跑前重选可能已改绑），请求补丁归属它。
                            queued.resolver_plugin_id = out.identity.clone();
                            // 解析窗口内插件被卸载会清掉 DB 绑定。普通任务：丢弃结果、按原始
                            // 链接继续（卸载语义）。二段解析任务的链接是分享页，绝不能直接下载：
                            // 交回 do_start_task 的守卫重新绑定（无可用插件则 fail-closed）。
                            let unbound = !adopted
                                && self
                                    .db
                                    .get_task_resolver(&task_id)
                                    .await
                                    .is_ok_and(|bound| bound.is_empty());
                            if unbound {
                                queued.resolver_plugin_id.clear();
                                if queued.resolver_item.is_empty() {
                                    queued.resolved = true;
                                } else {
                                    self.runs.release(&task_id);
                                }
                            } else {
                                if let Some(res) = applied {
                                    apply_resolve_to_queued(&mut queued, res);
                                }
                                if adopted {
                                    queued.resolver_plugin_id.clear();
                                    queued.resolver_item.clear();
                                }
                                queued.resolved = true;
                            }
                            self.do_start_task(*queued).await;
                            self.drain_queue().await;
                        }
                    }
                    ResolveKind::Resume => {
                        self.pending_resolve.remove(&task_id);
                        self.runs.release(&task_id);
                        // Some(res) 改写；None → 空 ResolveResult 表示放行（用原 url）。
                        // 经 resume_applied 字段传给 do_resume_task（避免改其签名/所有调用点）；
                        // do_resume_task 体首无条件取走该条目（含 DB 绑定已被卸载清空的分支）。
                        // 已落库为磁力任务的直接按库里的地址恢复。
                        if !adopted {
                            self.resume_applied
                                .insert(task_id.clone(), applied.unwrap_or_default());
                        }
                        self.do_resume_task(&task_id).await;
                        self.drain_queue().await;
                    }
                }
            }
            Err(e) => {
                // 「[插件]」前缀 = 客户端可提供「忽略插件重试」；二段解析任务（任务组成员 /
                // 插件订阅条目）的原始链接是分享页，忽略插件会被拒绝，换用不同前缀。
                let second_stage = match self.db.get_task_resolver_item(&task_id).await {
                    Ok(item) => !item.is_empty(),
                    Err(error) => {
                        crate::logger::report_error(
                            "download-manager",
                            "read resolver item",
                            &error,
                        );
                        false
                    }
                };
                let prefix = if second_stage {
                    "[解析插件]"
                } else {
                    "[插件]"
                };
                let msg = format!("{prefix} {}: {}", out.identity, e);
                log_warn!("[plugin-resolve] task {task_id} resolve failed: {msg}");
                if let Err(error) = self.db.update_task_status(&task_id, 4, &msg).await {
                    crate::logger::report_error("download-manager", "persist task state", &error);
                }
                self.sink.emit(EngineEvent::TaskProgress {
                    task_id: task_id.clone(),
                    status: 4,
                    downloaded_bytes: task.downloaded_bytes,
                    total_bytes: task.total_bytes,
                    speed: 0,
                    file_name: task.file_name.clone(),
                    save_dir: task.save_dir.clone(),
                    url: task.url.clone(),
                    error_message: msg,
                    upload_speed_bps: 0,
                    uploaded_bytes: task.uploaded_bytes,
                    seeding_status: task.seeding_status,
                    seeding_message: task.seeding_message.clone(),
                    seeding_time_secs: task.seeding_time_secs,
                });
                self.pending_resolve.remove(&task_id);
                self.runs.release(&task_id);
                self.announce_failure(&task_id).await;
                self.drain_queue().await;
            }
        }
    }

    /// 把解析出的磁力链接写成任务自己的地址，返回是否已写入；解析期间插件已被卸载时结果作废。
    ///
    /// # Errors
    /// 旧残片删不掉或写库失败：任务仍是原来的链接任务，恢复时会重新解析。
    #[cfg(feature = "plugins")]
    async fn adopt_resolved_magnet(
        &mut self,
        task_id: &str,
        magnet: &str,
    ) -> Result<bool, crate::error::DownloadError> {
        if self.db.get_task_resolver(task_id).await?.is_empty() {
            return Ok(false);
        }
        // 换地址之后就认不出先前直链下载的残片了，必须先删。
        let mut plan = self
            .plan_batch_deletion(&[task_id.to_owned()], BatchDeleteMode::KeepOutputs)
            .await?;
        if let Some(files) = plan.files.remove(task_id) {
            remove_deleted_task_files(task_id, &files, None).await?;
        }
        self.db.adopt_resolved_magnet(task_id, magnet).await?;
        self.checksum_preludes.remove(task_id);
        self.send_tasks_snapshot().await;
        Ok(true)
    }

    #[cfg(feature = "plugins")]
    pub(super) fn defer_failure_diagnostic(
        &mut self,
        task_id: &str,
        generation: u64,
        work: Vec<JoinHandle<()>>,
        deadline: tokio::time::Instant,
    ) {
        let tx = self.plugin_retry_tx.clone();
        let worker_task_id = task_id.to_owned();
        // Observe from the engine runtime, even if the plugin runtime stalls.
        let observer = tokio::spawn(async move {
            let callbacks = async {
                for job in work {
                    if let Err(error) = job.await
                        && error.is_panic()
                    {
                        tracing::warn!("plugin failure callback panicked");
                    }
                }
            };
            tokio::pin!(callbacks);
            if tokio::time::timeout_at(deadline, &mut callbacks)
                .await
                .is_err()
            {
                if tx
                    .send(PluginRetryEvent::FailurePending {
                        task_id: worker_task_id.clone(),
                        generation,
                    })
                    .is_err()
                {
                    return;
                }
                callbacks.await;
            }
            // A callback's retry send precedes its completion. Keep settlement
            // after all such sends, even if the diagnostic deadline expired.
            if tx
                .send(PluginRetryEvent::FailureSettled {
                    task_id: worker_task_id,
                    generation,
                })
                .is_err()
            {
                tracing::debug!("plugin retry receiver closed");
            }
        });
        self.pending_failure_diagnostics.insert(
            task_id.to_owned(),
            PendingFailureDiagnostic {
                generation,
                warned: false,
                retry_revoked: false,
                observer,
            },
        );
    }

    #[cfg(feature = "plugins")]
    pub(super) async fn current_failure_for_diagnostic(&self, task_id: &str) -> Option<TaskInfo> {
        if self.runs.is_active(task_id) || self.retry.is_scheduled(task_id) {
            return None;
        }
        match self.db.load_task_by_id(task_id).await {
            Ok(task) => task
                .filter(|task| task.status == 4 && task.error_message != CANCELLED_ERROR_MESSAGE),
            Err(error) => {
                crate::logger::report_error(
                    "download",
                    "load task failure for diagnostics",
                    &error,
                );
                None
            }
        }
    }

    #[cfg(feature = "plugins")]
    pub async fn handle_plugin_retry_event(&mut self, event: PluginRetryEvent) {
        let (task_id, generation, settled) = match event {
            PluginRetryEvent::Retry { task_id, delay_ms } => {
                self.plugin_request_retry(&task_id, delay_ms).await;
                return;
            }
            PluginRetryEvent::FailurePending {
                task_id,
                generation,
            } => (task_id, generation, false),
            PluginRetryEvent::FailureSettled {
                task_id,
                generation,
            } => (task_id, generation, true),
        };
        if !self
            .pending_failure_diagnostics
            .get(&task_id)
            .is_some_and(|pending| pending.generation == generation && (settled || !pending.warned))
        {
            return;
        }
        if settled {
            self.pending_failure_diagnostics.remove(&task_id);
        }
        if let Some(task) = self.current_failure_for_diagnostic(&task_id).await {
            if settled {
                let retries = self.retry.count(&task_id);
                log_terminal_task_failure(&task, generation, retries);
            } else if let Some(pending) = self.pending_failure_diagnostics.get_mut(&task_id) {
                log_pending_task_failure(&task, generation, "callback_deadline");
                pending.warned = true;
            }
        }
    }

    /// 插件 onError 命令式重试（actor 上下文，复用 auto_retry 账本限流）。
    #[cfg(feature = "plugins")]
    pub async fn plugin_request_retry(&mut self, task_id: &str, delay_ms: u64) {
        let from_interceptor = self.retry.take_interceptor_mark(task_id);
        if !from_interceptor && !self.retry.is_enabled() {
            return;
        }
        if self
            .pending_failure_diagnostics
            .get(task_id)
            .is_some_and(|pending| pending.retry_revoked)
        {
            return;
        }
        // 引擎自动重试/备用链路已为这次失败排程：插件再排一次会双倍扣配额并重复恢复。
        if self.retry.is_scheduled(task_id) || self.retry.failover(task_id).is_some() {
            return;
        }
        let task = match self.db.load_task_by_id(task_id).await {
            Ok(task) => task,
            Err(error) => {
                crate::logger::report_warning(
                    "download-manager",
                    "load task for plugin retry",
                    &error,
                );
                return;
            }
        };
        let Some(task) = task.filter(|t| {
            t.status == 4 && !t.record_flv && !requires_manual_resume(&t.error_message)
        }) else {
            return;
        };
        if from_interceptor {
            if !self.retry.consume_interceptor(task_id) {
                log_info!("[plugin] task {} 拦截器重试已达上限，忽略", task_id);
                return;
            }
        } else if self.retry.consume(task_id).is_none() {
            log_info!("[plugin] task {} 重试已达上限，忽略 requestRetry", task_id);
            return;
        }
        let delay = std::time::Duration::from_millis(delay_ms);
        self.retry_schedule(task_id, task.queue_id, delay);
    }

    /// do_start_task 体首守卫调用：占位 + 存 pending_resolve + spawn off-actor worker。
    #[cfg(feature = "plugins")]
    pub(super) async fn begin_resolve_start(&mut self, queued: QueuedTask) {
        let task_id = queued.task_id.clone();
        let identity = queued.resolver_plugin_id.clone();
        // 占位登记（用原始 url 算 is_bt，真实 generation/cancel_token）：
        // resolve 期间任务可被 pause/delete 触达、正确占并发计数；再入时被取代。
        let is_bt = is_magnet(&queued.url)
            || !queued.torrent_file_bytes.is_empty()
            || is_torrent_file_url(&queued.url);
        let resolve_token = CancellationToken::new();
        let site_user_agent_rules = self.site_user_agent_rules.clone();
        let Some(spawn_gen) = self
            .begin_run(
                &task_id,
                NewRun {
                    token: resolve_token.clone(),
                    is_bt,
                    queue_id: queued.queue_id.clone(),
                    site_user_agent_rules: site_user_agent_rules.clone(),
                },
            )
            .await
        else {
            return;
        };
        let (user_agent, policy) = self.plugin_resolve_user_agent(
            &queued.url,
            &queued.user_agent,
            &queued.extra_headers,
            &queued.queue_id,
            &site_user_agent_rules,
        );
        let req = crate::plugin::ResolveRequest {
            task_id: task_id.clone(),
            url: queued.url.clone(),
            auth_ref: String::new(),
            cookies: queued.cookies.clone(),
            referrer: queued.referrer.clone(),
            user_agent,
            extra_headers: queued.extra_headers.clone(),
            resolver_item: queued.resolver_item.clone(),
        };
        let has_audio_track = queued.audio_url.is_some();
        let plan = self.resolve_egress_plan(&task_id, &req.url, &queued.proxy_url, has_audio_track);
        self.pending_resolve.insert(
            task_id.clone(),
            PendingResolve::Start {
                queued: Box::new(queued),
                generation: spawn_gen,
                site_user_agent_rules,
            },
        );
        let unattended = self.db.is_task_unattended(&task_id).await.unwrap_or(false);
        let reselect = self.resolver_reselect(&task_id, &req.resolver_item).await;
        self.mark_resolving(&task_id).await;
        self.spawn_resolve_worker(
            task_id,
            identity,
            req,
            policy,
            plan,
            ResolveKind::Start,
            spawn_gen,
            unattended,
            reselect,
            resolve_token,
        );
    }

    /// 起跑前是否要为任务重新选择 resolver 插件（见 [`ResolverReselect`]）。读库失败按
    /// 「不重选」处理：沿用已绑定插件，与该插件独占匹配时的行为一致。
    #[cfg(feature = "plugins")]
    async fn resolver_reselect(&self, task_id: &str, resolver_item: &str) -> ResolverReselect {
        match self.db.is_task_resolver_choice_pending(task_id).await {
            Ok(true) => return ResolverReselect::Pending,
            Ok(false) => {}
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load plugin choice pending flag",
                    &error,
                );
                return ResolverReselect::No;
            }
        }
        // 二段解析任务沿用母任务插件；已有落盘进度的任务中途换 resolver 可能写坏文件。
        if !resolver_item.is_empty() {
            return ResolverReselect::No;
        }
        let fresh = async {
            match self.db.load_task_by_id(task_id).await? {
                Some(task) => self.never_started(&task).await,
                None => Ok(false),
            }
        }
        .await;
        match fresh {
            Ok(true) => ResolverReselect::IfSuperseded,
            Ok(false) => ResolverReselect::No,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load task for resolver reselect",
                    &error,
                );
                ResolverReselect::No
            }
        }
    }

    /// Resolve the source context separately from the host-only per-target fetch policy.
    /// Exact-origin request headers are private and must not be copied into JavaScript.
    #[cfg(feature = "plugins")]
    fn plugin_resolve_user_agent(
        &self,
        url: &str,
        explicit: &str,
        extra_headers: &HashMap<String, String>,
        queue_id: &str,
        rules: &SiteUserAgentRules,
    ) -> (String, Option<Arc<ResolveUserAgent>>) {
        let explicit = crate::http_request::selected_user_agent(extra_headers).unwrap_or(explicit);
        let fallback = self.resolved_task_ua("", queue_id);
        let policy = ResolveUserAgent::new(
            url,
            explicit,
            fallback,
            rules.clone(),
            self.site_request_headers.clone(),
        );
        // 与 flux.fetch 使用同一来源选择逻辑，只把选中的 UA 交给脚本。
        let context = reqwest::Url::parse(url)
            .ok()
            .and_then(|source| policy.for_url(&source))
            .and_then(|ua| std::str::from_utf8(ua.as_bytes()).ok())
            .unwrap_or(if explicit.trim().is_empty() {
                fallback
            } else {
                explicit
            });
        (context.to_owned(), policy.scoped())
    }

    /// resolve 开始：落库并广播「准备中」(5)，插件解析（yt-dlp 可能要数秒）期间各端
    /// 显示进行中而不是「等待中」。与下载器探测阶段同一约定：重启时
    /// `reset_incomplete_tasks_to_paused` 把 5 归为暂停并交给自动恢复。
    /// 落库失败只记录：状态展示不阻断解析。
    #[cfg(feature = "plugins")]
    async fn mark_resolving(&self, task_id: &str) {
        if let Err(error) = self.db.update_task_status(task_id, 5, "").await {
            crate::logger::report_error("download-manager", "persist resolving state", &error);
            return;
        }
        self.emit_progress_from_db(task_id, 5, 0, "", 0).await;
    }

    /// do_resume_task 体首守卫调用：对称占位（防 resumeAll 并发双 resolve）+ spawn。
    #[cfg(feature = "plugins")]
    pub(super) async fn begin_resolve_resume(&mut self, task_id: &str, identity: String) {
        let task = match self.db.load_task_by_id(task_id).await {
            Ok(Some(t)) => t,
            Ok(None) => return,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load task for plugin resume",
                    &error,
                );
                self.fail_start(task_id, format!("database error: {error}"), "", false)
                    .await;
                return;
            }
        };
        let (cookies, referrer, extra_headers) =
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
        let resolver_item = match self.db.get_task_resolver_item(task_id).await {
            Ok(item) => item,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load plugin resume resolver selection",
                    &error,
                );
                self.fail_start(
                    task_id,
                    format!("load resolver selection: {error}"),
                    &task.queue_id,
                    is_bt_url(&task.url),
                )
                .await;
                return;
            }
        };
        let unattended = match self.db.is_task_unattended(task_id).await {
            Ok(unattended) => unattended,
            Err(error) => {
                crate::logger::report_error(
                    "download-manager",
                    "load plugin resume unattended setting",
                    &error,
                );
                self.fail_start(
                    task_id,
                    format!("load unattended setting: {error}"),
                    &task.queue_id,
                    is_bt_url(&task.url),
                )
                .await;
                return;
            }
        };
        // 对称占位：resolve-wait 期间任务须已登记，否则 resume_task_inner
        // 重入检查恒 false，resumeAll/双击/自动重试会并发 spawn 第二个 resolve。
        let resolve_token = CancellationToken::new();
        let site_user_agent_rules = self.site_user_agent_rules.clone();
        let Some(spawn_gen) = self
            .begin_run(
                task_id,
                NewRun {
                    token: resolve_token.clone(),
                    is_bt: is_bt_url(&task.url),
                    queue_id: task.queue_id.clone(),
                    site_user_agent_rules: site_user_agent_rules.clone(),
                },
            )
            .await
        else {
            return;
        };
        let (user_agent, policy) = self.plugin_resolve_user_agent(
            &task.url,
            "",
            &extra_headers,
            &task.queue_id,
            &site_user_agent_rules,
        );
        let req = crate::plugin::ResolveRequest {
            task_id: task_id.to_string(),
            url: task.url.clone(),
            auth_ref: String::new(),
            cookies,
            referrer,
            user_agent,
            extra_headers,
            resolver_item,
        };
        let plan = self.resolve_egress_plan(task_id, &req.url, &task.proxy_url, false);
        self.pending_resolve.insert(
            task_id.to_string(),
            PendingResolve::Resume {
                generation: spawn_gen,
                site_user_agent_rules,
            },
        );
        let reselect = self.resolver_reselect(task_id, &req.resolver_item).await;
        self.mark_resolving(task_id).await;
        self.spawn_resolve_worker(
            task_id.to_string(),
            identity,
            req,
            policy,
            plan,
            ResolveKind::Resume,
            spawn_gen,
            unattended,
            reselect,
            resolve_token,
        );
    }

    /// Update the cloud-issued DoH resolver endpoint list (config
    /// `cdn_resolver_endpoints`，JSON 字符串数组)。校验与回退语义见
    /// [`crate::cdn::resolver::set_dynamic_endpoints`]。
    pub fn set_cdn_resolver_endpoints(&mut self, json: &str) {
        crate::cdn::resolver::set_dynamic_endpoints(json);
    }

    /// 任务有效 UA 的解析优先级：任务 > 队列 > 全局。任务 client 与多 CDN
    /// pinned client 共用此结果（两者 UA 必须逐字节一致）。
    pub(super) fn resolved_task_ua<'a>(&'a self, user_agent: &'a str, queue_id: &str) -> &'a str {
        let queue_ua = self
            .queue
            .settings
            .get(queue_id)
            .map(|q| q.default_user_agent.as_str())
            .unwrap_or("");
        if !user_agent.trim().is_empty() {
            user_agent
        } else if !queue_ua.trim().is_empty() {
            queue_ua
        } else if !self.global_user_agent.trim().is_empty() {
            self.global_user_agent.as_str()
        } else {
            ""
        }
    }

    /// 构造任务的拦截器：插件启用且有匹配项时为插件实现，否则为空实现。
    pub(super) async fn task_interceptor(
        &self,
        task_id: &str,
        source_url: &str,
        current_url: &str,
    ) -> Arc<dyn crate::intercept_port::TaskInterceptor> {
        #[cfg(feature = "plugins")]
        if let Some(pm) = &self.plugin_manager {
            if !task_id.is_empty() {
                match self.db.is_folder_import(task_id).await {
                    Ok(false) => {}
                    Ok(true) => return crate::intercept::noop(),
                    Err(error) => {
                        crate::logger::report_error(
                            "download-manager",
                            "check import origin",
                            &error,
                        );
                        return crate::intercept::noop();
                    }
                }
            }
            return pm.task_interceptor(task_id, source_url, current_url).await;
        }
        #[cfg(not(feature = "plugins"))]
        let _ = (task_id, source_url, current_url);
        crate::intercept::noop()
    }

    /// 清理某任务的 resolve 等待态（pause/cancel/delete 感知，即时生效 + 与
    /// on_resolve_ready 的 DB 复查形成双保险）。feature 关时为空操作。
    #[cfg(feature = "plugins")]
    pub(super) fn clear_pending_resolve(&mut self, task_id: &str) {
        self.pending_resolve.remove(task_id);
        self.resume_applied.remove(task_id);
        self.resolved_egress.remove(task_id);
    }

    #[cfg(not(feature = "plugins"))]
    pub(super) fn clear_pending_resolve(&mut self, _task_id: &str) {}

    /// 任务是否有进行中的 off-actor resolve（占位在 active_tasks、DB 仍是 paused/error）。
    #[cfg(feature = "plugins")]
    pub(super) fn has_pending_resolve(&self, task_id: &str) -> bool {
        self.pending_resolve.contains_key(task_id)
    }

    #[cfg(not(feature = "plugins"))]
    pub(super) fn has_pending_resolve(&self, _task_id: &str) -> bool {
        false
    }

    /// 保存目录兜底链：订阅目录 → 队列默认目录 → 全局默认目录（§3.1）。
    pub(super) fn resolve_rss_save_dir(&self, source_dir: &str, queue_id: &str) -> String {
        if !source_dir.is_empty() {
            return source_dir.to_string();
        }
        let queue_dir = self
            .queue
            .settings
            .get(if queue_id.is_empty() {
                MAIN_QUEUE_ID
            } else {
                queue_id
            })
            .map(|q| q.default_save_dir.as_str())
            .unwrap_or("");
        if queue_dir.is_empty() {
            self.default_save_dir.clone()
        } else {
            queue_dir.to_string()
        }
    }
}
