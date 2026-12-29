//! 插件写操作与市场数据：安装 / 更新 / 卸载 / 启停 / 重载、权限确认与授权流程、
//! 详情面板与操作记录页的入口。页面渲染见 `home` / `market_page`。

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Instant,
};

use fluxdown_protocol::{InstalledPlugin, MarketEntryDto, PluginDto, PrivatePluginListDto, method};
use fluxdown_ui_components::{BusyHold, toast};
use gpui::{AppContext as _, Context, Entity, SharedString, Window};
use gpui_component::{
    WindowExt as _,
    input::{InputEvent, InputState},
};

use super::{
    private_plugins::parse_private_list, resolver_conflicts::AskCard, sync_consent::SyncConsentUi,
};
use crate::{
    ExtensionsPage, ExtensionsView, PluginViewSlot,
    components::{
        panel::{
            AuthSection, PanelParts, PanelRequest, PanelTab, PanelTarget, PluginPanel,
            open_panel_dialog,
        },
        plugin_audit::PluginAudit,
        plugin_auth::PluginAuthDialog,
        plugin_consent::{ConsentAction, ConsentRequest, ConsentSection},
        plugin_detail::{DetailBody, PluginDetail},
        plugin_settings::{PluginSettingsForm, PluginSettingsTabs},
    },
    controller::{COMPONENT_KINDS, component_wire_name, grant_plugin_consent},
    error_text,
    list_motion::ListMotion,
    market::{
        ConsentFlow, MarketChannel, MarketSort, confirmation_holds, consent_flow, hosts_to_confirm,
        latest_per_plugin, market_needs_load, permissions_to_confirm, replaces_local_plugin,
        risk_of,
    },
    plugin_detail_text,
};

/// 市场列表每次展开的条数。
pub const MARKET_PAGE_SIZE: usize = 50;

/// 插件写操作类型；结果提示按此分流。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginOp {
    Install,
    Update,
    Uninstall,
    SetEnabled(bool),
    Reload,
}

/// 用户安装前确认过的（权限，主机）。
pub(crate) type ConfirmedSets = (Vec<String>, Vec<String>);

#[derive(Default)]
pub(crate) struct PluginsUi {
    /// 「开发模式」开关（会话内本地状态，默认关）：控制手动安装区（zip / 目录）是否渲染。
    pub dev_mode: bool,
    /// Last install or update failure shown above the installation controls.
    install_error: Option<String>,
    /// Last reload failure for each affected plugin row.
    reload_errors: HashMap<String, String>,
    pub dev_dir: String,
    pub installing_file: bool,
    pub installing_dir: bool,
    /// 有写操作在途的插件标识（禁用其卡片上的控件）。
    pub busy: HashSet<String>,
    /// 「重新加载」在途的 dev 插件（按钮显示转圈）；是 `busy` 的子集。
    pub reloading: HashSet<String>,
    /// 「卸载」在途的插件（仅该按钮转圈）；是 `busy` 的子集。
    pub uninstalling: HashSet<String>,
    /// 点击「重新加载」后的最短转圈保持，按插件标识。
    pub reload_holds: HashMap<String, BusyHold>,
    /// 点击「刷新市场」后的最短转圈保持（自动加载不启动）。
    pub market_hold: BusyHold,
    pub market: MarketUi,
    /// 专属插件（私有商店）目录；与公开市场分开存放，不持久化。
    pub private: super::private_plugins::PrivateUi,
    pub site_defaults: super::site_defaults::SiteDefaultsUi,
    /// 安装 / 更新 / 重载成功、等待插件列表追上后再判定授权流程的插件；
    /// 值 = 市场路径下用户安装前确认过的（权限，主机）。
    pub awaiting_consent: HashMap<String, Option<ConfirmedSets>>,
    /// 市场安装在途时用户已确认的（权限，主机），按插件 id。
    pub market_confirmed: HashMap<String, ConfirmedSets>,
    /// 其他设备同步来、等待本机授权的插件（置顶并提示）。
    pub sync_consent: SyncConsentUi,
    /// 已安装列表的增减动画。
    pub rows: ListMotion<PluginDto>,
    /// 首页「多个插件可用」提示卡的增减动画（按站点）。
    pub conflict_cards: ListMotion<AskCard>,
}

pub(crate) struct MarketUi {
    pub requested: bool,
    pub loading: bool,
    pub error: Option<String>,
    /// 索引原始条目（每插件每版本一条）；用于查询已安装版本的撤回标记。
    pub entries: Vec<MarketEntryDto>,
    /// 每插件一条：引擎实际会安装的版本（见 [`latest_per_plugin`]）。
    pub catalog: Vec<MarketEntryDto>,
    pub search: Option<Entity<InputState>>,
    pub sort: MarketSort,
    pub favorites_only: bool,
    pub favorites: super::market_favorites::FavoritesUi,
    pub limit: usize,
    /// 安装 / 更新在途的市场插件 id。
    pub pending: HashSet<String>,
    /// 上次加载因断连失败；重连后重新加载一次。
    pub retry_on_reconnect: bool,
    /// 上次成功加载完成的时刻；超过 `MARKET_MAX_AGE` 后再次渲染插件页会重新拉取。
    pub loaded_at: Option<Instant>,
}

impl Default for MarketUi {
    fn default() -> Self {
        Self {
            requested: false,
            loading: false,
            error: None,
            entries: Vec::new(),
            catalog: Vec::new(),
            search: None,
            sort: MarketSort::default(),
            favorites_only: false,
            favorites: super::market_favorites::FavoritesUi::default(),
            limit: MARKET_PAGE_SIZE,
            pending: HashSet::new(),
            retry_on_reconnect: false,
            loaded_at: None,
        }
    }
}

impl ExtensionsView {
    /// 同步状态变过之后重新拉取待处理项里「等待授权」的插件；渲染中只做判定与派发。
    pub(crate) fn ensure_sync_consent(&mut self, cx: &mut Context<Self>) {
        let status = self.controller.sync_status();
        if !self
            .plugins
            .sync_consent
            .needs_load(status, self.controller.is_stale())
        {
            return;
        }
        let status = status.clone();
        self.plugins.sync_consent.begin_load();
        let future = self
            .controller
            .port()
            .call(method::AGENT_SYNC_PENDING, serde_json::json!({}));
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update(cx, |this, cx| {
                this.plugins.sync_consent.absorb(status, result);
                cx.notify();
            }) else {
                // 扩展视图已释放，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }

    pub(crate) fn ensure_market_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(search) = &self.plugins.market.search {
            return search.clone();
        }
        let placeholder = self
            .translator
            .read(cx)
            .text("marketSearchPlaceholder")
            .to_owned();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.plugins.market.limit = MARKET_PAGE_SIZE;
                cx.notify();
            }
        })
        .detach();
        self.plugins.market.search = Some(search.clone());
        search
    }

    pub(crate) fn ensure_market_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controller.is_stale() || self.plugins.market.loading {
            return;
        }
        let market = &self.plugins.market;
        if !market_needs_load(
            market.requested,
            market.retry_on_reconnect,
            market.error.is_some(),
            market.loaded_at,
            Instant::now(),
        ) {
            return;
        }
        self.load_market(window, cx);
    }

    pub(crate) fn load_market(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let market = &mut self.plugins.market;
        market.requested = true;
        market.loading = true;
        market.error = None;
        market.retry_on_reconnect = false;
        self.load_favorites(window, cx);
        let future = self.controller.market_list();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;

            let Ok(()) = this.update(cx, |this, cx| {
                let market = &mut this.plugins.market;
                market.loading = false;
                match result.and_then(parse_market_entries) {
                    Ok(entries) => {
                        market.catalog = latest_per_plugin(&entries);
                        market.entries = entries;
                        market.error = None;
                        market.loaded_at = Some(Instant::now());
                    }
                    Err(error) => {
                        // 断连类失败：daemon 恢复后自动重试一次（其他失败保持手动刷新，避免重绘循环）。
                        market.retry_on_reconnect = this.controller.is_stale()
                            && matches!(
                                error.code,
                                fluxdown_protocol::ApplicationErrorCode::Unavailable
                                    | fluxdown_protocol::ApplicationErrorCode::Timeout
                            );
                        market.error = Some(error_text(this.translator.read(cx), &error));
                    }
                }
                cx.notify();
            }) else {
                // 扩展视图已释放，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }

    pub(crate) fn pick_plugin_zip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.plugins.installing_file {
            return;
        }
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                self.translator
                    .read(cx)
                    .text("pluginInstallZipButton")
                    .to_owned(),
            )),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.plugins.installing_file = true;
                this.plugins.install_error = None;
                let future = this
                    .controller
                    .install_plugin_file(path.display().to_string());
                cx.spawn_in(window, async move |this, cx| {
                    let result = future.await;
                    let Ok(()) = this.update_in(cx, |this, window, cx| {
                        this.plugins.installing_file = false;
                        this.finish_plugin_op(PluginOp::Install, result, window, cx);
                        cx.notify();
                    }) else {
                        // 扩展页或窗口已释放，停止回写安装结果。
                        return;
                    };
                })
                .detach();
                cx.notify();
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    pub(crate) fn pick_dev_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.first()
            {
                let text = path.display().to_string();

                let Ok(()) = this.update(cx, |this, cx| {
                    this.plugins.dev_dir = text;
                    cx.notify();
                }) else {
                    // 扩展视图已释放，结束回调，不再更新状态。
                    return;
                };
            }
        })
        .detach();
    }

    pub(crate) fn install_dev_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.plugins.dev_dir.is_empty() || self.plugins.installing_dir {
            return;
        }
        self.plugins.installing_dir = true;
        self.plugins.install_error = None;
        let future = self
            .controller
            .install_plugin_dev(self.plugins.dev_dir.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.plugins.installing_dir = false;
                if result.is_ok() {
                    this.plugins.dev_dir.clear();
                }
                this.finish_plugin_op(PluginOp::Install, result, window, cx);
                cx.notify();
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    /// 市场安装 / 更新入口：daemon / agent 会重新拉取目录并安装当时最新条目，因此先按条目所属
    /// 渠道（公开市场 / 专属插件）拉取最新目录，按最新条目确认权限（新装确认全部权限，
    /// 更新只确认新增权限）；无需确认时直接执行。
    pub(crate) fn request_market_install(
        &mut self,
        entry: MarketEntryDto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.plugins.market.pending.insert(entry.plugin_id.clone()) {
            return;
        }
        cx.notify();
        let target = MarketTarget {
            channel: MarketChannel::of(&entry),
            plugin_id: entry.plugin_id,
        };
        self.recheck_market_install(target, None, window, cx);
    }

    /// 把重新拉取的目录写回对应渠道的页面状态，返回目标插件的最新可装条目。
    /// 专属目录的写回带发起时的登录态计数：期间登录态变化则丢弃，此时也找不到条目。
    fn absorb_catalog(
        &mut self,
        fetched: FetchedCatalog,
        plugin_id: &str,
        private_epoch: u64,
    ) -> Option<MarketEntryDto> {
        match fetched {
            FetchedCatalog::Public(entries) => {
                let catalog = latest_per_plugin(&entries);
                let latest = catalog.iter().find(|e| e.plugin_id == plugin_id).cloned();
                let market = &mut self.plugins.market;
                market.catalog = catalog;
                market.entries = entries;
                market.error = None;
                latest
            }
            FetchedCatalog::Private(dto) => {
                let private = &mut self.plugins.private;
                private.absorb(private_epoch, dto);
                private
                    .catalog()
                    .iter()
                    .find(|e| e.plugin_id == plugin_id)
                    .cloned()
            }
        }
    }

    /// 重新拉取目录后继续安装流程。`confirmed` = 用户已确认过的（版本，权限，主机）：
    /// 仍覆盖最新条目才直接安装，否则按最新条目重新确认。`pending` 由调用方置位。
    fn recheck_market_install(
        &mut self,
        target: MarketTarget,
        confirmed: Option<(String, Vec<String>, Vec<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let channel = target.channel;
        let private_epoch = self.plugins.private.epoch();
        let future = match channel {
            MarketChannel::Public => self.controller.market_list(),
            MarketChannel::Private => self.controller.private_plugins(),
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await.and_then(|value| match channel {
                MarketChannel::Public => parse_market_entries(value).map(FetchedCatalog::Public),
                MarketChannel::Private => parse_private_list(value).map(FetchedCatalog::Private),
            });

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                let plugin_id = target.plugin_id.as_str();
                let op = if this.controller.plugin(plugin_id).is_some() {
                    PluginOp::Update
                } else {
                    PluginOp::Install
                };
                let fetched = match result {
                    Ok(fetched) => fetched,
                    Err(error) => {
                        this.plugins.market.pending.remove(plugin_id);
                        this.finish_plugin_op(op, Err(error), window, cx);
                        cx.notify();
                        return;
                    }
                };
                let Some(latest) = this.absorb_catalog(fetched, plugin_id, private_epoch) else {
                    this.plugins.market.pending.remove(plugin_id);
                    let error = fluxdown_protocol::RpcErrorData::new(
                        fluxdown_protocol::ApplicationErrorCode::NotFound,
                        false,
                    )
                    .with_reason(fluxdown_protocol::ErrorReason::PluginNotInMarket);
                    this.finish_plugin_op(op, Err(error), window, cx);
                    cx.notify();
                    return;
                };
                let installed = this.controller.plugin(plugin_id);
                let permissions = permissions_to_confirm(&latest, installed);
                let hosts = hosts_to_confirm(&latest, installed);
                let holds = match &confirmed {
                    Some((version, granted_permissions, granted_hosts)) => confirmation_holds(
                        version,
                        granted_permissions,
                        granted_hosts,
                        &latest,
                        installed,
                    ),
                    // 私有安装将替换本机同名的非私有插件时，即使没有新增权限也要弹确认（带替换警示）。
                    None => {
                        permissions.is_empty()
                            && hosts.is_empty()
                            && !replaces_local_plugin(&latest, installed)
                    }
                };
                if holds {
                    let version = latest.version.clone();
                    let confirmed_sets = match confirmed {
                        Some((_, granted_permissions, granted_hosts)) => {
                            (granted_permissions, granted_hosts)
                        }
                        None => (permissions, hosts),
                    };
                    this.start_market_install(target, version, op, confirmed_sets, window, cx);
                } else {
                    this.plugins.market.pending.remove(plugin_id);
                    this.confirm_market_permissions(latest, op, permissions, hosts, window, cx);
                    cx.notify();
                }
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    /// 市场安装 / 更新前的权限确认：在详情面板里展示权限、网络主机与风险等级。
    fn confirm_market_permissions(
        &mut self,
        entry: MarketEntryDto,
        op: PluginOp,
        permissions: Vec<String>,
        hosts: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let translator = self.translator.read(cx);
        let (body_key, ok_key) = if op == PluginOp::Update {
            ("pluginPermConfirmUpdateBody", "pluginPermConfirmUpdateOk")
        } else {
            ("pluginPermConfirmInstallBody", "pluginPermConfirmInstallOk")
        };
        let request = ConsentRequest {
            intro: {
                let mut intro = translator
                    .text_with(body_key, &[("version", &entry.version)])
                    .to_owned();
                if replaces_local_plugin(&entry, self.controller.plugin(&entry.plugin_id)) {
                    intro.push_str("\n\n");
                    intro.push_str(translator.text("privatePluginReplaceWarning"));
                }
                intro.into()
            },
            ok_label: translator.text(ok_key).to_owned().into(),
            risk: risk_of(&entry.permissions).to_owned(),
            permissions: permissions.clone(),
            network_hosts: hosts.clone(),
            page_scripts: Vec::new(),
        };
        let view = cx.entity().downgrade();
        let target = MarketTarget {
            channel: MarketChannel::of(&entry),
            plugin_id: entry.plugin_id.clone(),
        };
        let version = entry.version.clone();
        let on_confirm = Rc::new(move |window: &mut Window, cx: &mut gpui::App| {
            // 页面已释放时未提交安装，不能报告确认成功。
            view.update(cx, |this, cx| {
                // 确认后重新核对目录：daemon / agent 安装的是当时最新条目。
                this.plugins.market.pending.insert(target.plugin_id.clone());
                cx.notify();
                this.recheck_market_install(
                    target.clone(),
                    Some((version.clone(), permissions.clone(), hosts.clone())),
                    window,
                    cx,
                );
            })
            .is_ok()
        });
        self.open_panel(
            PanelRequest {
                target: PanelTarget::Market(Box::new(entry)),
                tab: PanelTab::Overview,
                consent: Some((request, ConsentAction::Confirm(on_confirm))),
                arm_uninstall: false,
            },
            window,
            cx,
        );
    }

    /// 调用方已把 `target.plugin_id` 放入 `pending`；安装结束（成功或失败）时移除。
    /// `confirmed` = 用户安装前确认的（权限，主机），安装成功后用于判定能否直接授权。
    /// 公开市场走 `daemon.plugin.marketInstall`，专属插件走 `agent.privatePlugin.install`。
    fn start_market_install(
        &mut self,
        target: MarketTarget,
        version: String,
        op: PluginOp,
        confirmed: (Vec<String>, Vec<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.plugins.market.pending.insert(target.plugin_id.clone());
        self.plugins
            .market_confirmed
            .insert(target.plugin_id.clone(), confirmed);
        cx.notify();
        let plugin_id = target.plugin_id.clone();
        let future = match target.channel {
            MarketChannel::Public => self.controller.market_install(plugin_id, version),
            MarketChannel::Private => self.controller.private_install(plugin_id, version),
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                // 目录在确认之后发布了新版本：提示后刷新同渠道目录并按最新条目重新确认权限。
                if let Err(error) = &result
                    && error.reason == Some(fluxdown_protocol::ErrorReason::MarketVersionChanged)
                {
                    this.plugins.market_confirmed.remove(&target.plugin_id);
                    this.finish_plugin_op(op, result, window, cx);
                    this.recheck_market_install(target, None, window, cx);
                    cx.notify();
                    return;
                }
                this.plugins.market.pending.remove(&target.plugin_id);
                this.finish_plugin_op(op, result, window, cx);
                // 失败时清理残留；成功时 `finish_plugin_op` 已取走。
                this.plugins.market_confirmed.remove(&target.plugin_id);
                cx.notify();
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    fn run_plugin_op(
        &mut self,
        identity: String,
        op: PluginOp,
        future: crate::PortFuture<serde_json::Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.plugins.busy.insert(identity.clone()) {
            return;
        }
        if op == PluginOp::Uninstall {
            self.plugins.uninstalling.insert(identity.clone());
        }
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                if op == PluginOp::Reload
                    && let Err(error) = &result
                {
                    let translator = this.translator.read(cx);
                    let detail = error
                        .plugin_detail
                        .as_ref()
                        .and_then(|detail| plugin_detail_text(translator, detail))
                        .unwrap_or_else(|| error_text(translator, error));
                    let message =
                        translator.text_with("pluginOpReloadFailed", &[("message", &detail)]);
                    this.plugins.reload_errors.insert(identity.clone(), message);
                }
                if op == PluginOp::Uninstall && result.is_ok() {
                    this.plugins.reload_errors.remove(&identity);
                }
                this.plugins.busy.remove(&identity);
                this.plugins.reloading.remove(&identity);
                this.plugins.uninstalling.remove(&identity);
                if op == PluginOp::SetEnabled(true) && result.is_ok() {
                    this.notify_resolver_conflicts(identity, window, cx);
                }
                this.finish_plugin_op(op, result, window, cx);
                cx.notify();
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    pub(crate) fn set_enabled(
        &mut self,
        identity: String,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let future = self
            .controller
            .set_plugin_enabled(identity.clone(), enabled);
        self.run_plugin_op(identity, PluginOp::SetEnabled(enabled), future, window, cx);
    }

    /// 重新加载按钮是否转圈（请求在途或最短转圈保持中）。
    pub(crate) fn is_reloading(&self, identity: &str) -> bool {
        self.plugins.reloading.contains(identity)
            || self
                .plugins
                .reload_holds
                .get(identity)
                .is_some_and(BusyHold::is_held)
    }

    pub(crate) fn reload_error(&self, identity: &str) -> Option<&str> {
        self.plugins.reload_errors.get(identity).map(String::as_str)
    }

    pub(crate) fn install_error(&self) -> Option<&str> {
        self.plugins.install_error.as_deref()
    }

    /// 关闭安装 / 重载失败提示。
    pub(crate) fn dismiss_failure(&mut self, identity: Option<&str>, cx: &mut Context<Self>) {
        match identity {
            Some(identity) => {
                self.plugins.reload_errors.remove(identity);
            }
            None => self.plugins.install_error = None,
        }
        cx.notify();
    }

    pub(crate) fn reload_plugin(
        &mut self,
        identity: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.plugins.busy.contains(&identity) {
            return;
        }
        self.plugins.reload_errors.remove(&identity);
        self.plugins.reloading.insert(identity.clone());
        self.plugins
            .reload_holds
            .entry(identity.clone())
            .or_default()
            .start(cx);
        let future = self.controller.reload_plugin_dev(identity.clone());
        self.run_plugin_op(identity, PluginOp::Reload, future, window, cx);
    }

    /// 写操作结果的全局提示；安装成功且缺少基础组件时追加依赖提醒。
    fn finish_plugin_op(
        &mut self,
        op: PluginOp,
        result: Result<serde_json::Value, fluxdown_protocol::RpcErrorData>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let translator = self.translator.read(cx);
        match (op, result) {
            (op @ (PluginOp::Install | PluginOp::Update), Ok(value)) => {
                self.plugins.install_error = None;
                let key = if op == PluginOp::Update {
                    "pluginOpUpdateSuccess"
                } else {
                    "pluginOpInstallSuccess"
                };
                self.toast_success(translator.text(key).to_owned(), window, cx);
                if let Ok(installed) = serde_json::from_value::<InstalledPlugin>(value) {
                    self.plugins.reload_errors.remove(&installed.identity);
                    self.notify_resolver_conflicts(installed.identity.clone(), window, cx);
                    self.track_consent(installed.identity);
                    if !installed.missing_components.is_empty() {
                        self.show_missing_components(&installed.missing_components, window, cx);
                    }
                }
            }
            (PluginOp::Uninstall, Ok(_)) => {
                let message = translator.text("pluginOpUninstallSuccess").to_owned();
                self.toast_success(message, window, cx);
            }
            (PluginOp::Reload, Ok(value)) => {
                let message = translator.text("pluginOpReloadSuccess").to_owned();
                let installed = serde_json::from_value::<InstalledPlugin>(value).ok();
                let missing = installed
                    .as_ref()
                    .map(|installed| installed.missing_components.clone())
                    .unwrap_or_default();
                if let Some(installed) = installed {
                    self.track_consent(installed.identity);
                }
                self.toast_success(message, window, cx);
                if !missing.is_empty() {
                    self.show_missing_components(&missing, window, cx);
                }
            }
            (PluginOp::SetEnabled(_), Ok(_)) => {}
            (op, Err(error)) => {
                let detail = error_text(translator, &error);
                let key = match op {
                    PluginOp::Install => "pluginOpInstallFailed",
                    PluginOp::Update => "pluginOpUpdateFailed",
                    PluginOp::Uninstall => "pluginOpUninstallFailed",
                    PluginOp::SetEnabled(_) => "pluginOpEnabledFailed",
                    PluginOp::Reload => "pluginOpReloadFailed",
                };
                let message = translator.text_with(key, &[("message", &detail)]);
                if matches!(op, PluginOp::Install | PluginOp::Update) {
                    let diagnostic = error
                        .plugin_detail
                        .as_ref()
                        .and_then(|detail| plugin_detail_text(translator, detail));
                    let detail = diagnostic.as_deref().unwrap_or(&detail);
                    self.plugins.install_error =
                        Some(translator.text_with(key, &[("message", detail)]));
                }
                self.toast_error(message, window, cx);
            }
        }
    }

    fn notify_resolver_conflicts(
        &self,
        identity: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The write has completed, but PluginsChanged and its RPC reply
        // travel independently. Read the host rather than the rendered list.
        let list = self.controller.list_plugins();
        cx.spawn_in(window, async move |this, cx| {
            let result = list.await.and_then(|value| {
                serde_json::from_value::<Vec<PluginDto>>(value).map_err(|_| {
                    fluxdown_protocol::RpcErrorData::new(
                        fluxdown_protocol::ApplicationErrorCode::Internal,
                        false,
                    )
                })
            });
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                let translator = this.translator.read(cx);
                match result {
                    Ok(plugins) => {
                        if let Some(message) = super::resolver_conflicts::conflict_notice(
                            &plugins,
                            &this.plugins.site_defaults.entries,
                            &identity,
                            translator,
                        ) {
                            let title =
                                translator.text("pluginResolverConflictsHeading").to_owned();
                            window.push_notification(
                                toast::titled(toast::ToastTone::Warning, title, message),
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        let detail = error_text(translator, &error);
                        let message = translator.text_with(
                            "pluginResolverUrlConflictsCheckFailed",
                            &[("message", &detail)],
                        );
                        this.toast_error(message, window, cx);
                    }
                }
            }) else {
                // The extensions view or window closed before the host replied.
                return;
            };
        })
        .detach();
    }

    fn show_missing_components(
        &self,
        missing: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let translator = self.translator.read(cx);
        let names = missing
            .iter()
            .map(|component| {
                COMPONENT_KINDS
                    .into_iter()
                    .find(|kind| component_wire_name(*kind) == component)
                    .map(|kind| {
                        translator
                            .text(super::managed_components::title_key(kind))
                            .to_owned()
                    })
                    .unwrap_or_else(|| component.clone())
            })
            .collect::<Vec<_>>()
            .join(", ");
        let title = SharedString::from(translator.text("pluginDepsMissingTitle").to_owned());
        let body = SharedString::from(
            translator.text_with("pluginDepsMissingBody", &[("components", &names)]),
        );
        let later = SharedString::from(translator.text("pluginDepsLater").to_owned());
        let go = SharedString::from(translator.text("pluginDepsGoToComponents").to_owned());
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let view = view.clone();
            alert
                .title(fluxdown_ui_components::dialog_title(title.clone(), cx))
                .description(body.clone())
                .footer(fluxdown_ui_components::dialog_footer(
                    Some(later.clone()),
                    go.clone(),
                    fluxdown_ui_components::DialogIntent::Confirm,
                    cx,
                ))
                .on_ok(move |_, _, cx| {
                    // 页面已释放时无法跳转，不能报告确认成功。
                    view.update(cx, |this, cx| {
                        this.show_page(ExtensionsPage::Components, cx)
                    })
                    .is_ok()
                })
        });
    }

    pub(crate) fn uninstall_plugin(
        &mut self,
        identity: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let future = self.controller.uninstall_plugin(identity.clone());
        self.run_plugin_op(identity, PluginOp::Uninstall, future, window, cx);
    }

    /// 打开详情面板；已安装插件有待授权项时自动带上授权区。
    pub(crate) fn open_panel(
        &mut self,
        request: PanelRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PanelRequest {
            target,
            tab,
            mut consent,
            arm_uninstall,
        } = request;
        let translator = self.translator.read(cx).clone();
        let mut tabs = vec![PanelTab::Overview];
        let (identity, detail, market, live, port) = match target {
            PanelTarget::Installed(identity) => {
                let Some(plugin) = self.controller.plugin(&identity) else {
                    return;
                };
                let mut detail = PluginDetail::from_plugin(plugin);
                detail.stale = self.controller.is_stale();
                detail.sync_enabled = self.controller.sync_status().enabled;
                let failed = plugin.load_status == "Failed";
                if !failed && (!plugin.settings.is_empty() || self.settings_view(plugin).is_some())
                {
                    tabs.push(PanelTab::Settings);
                }
                if !failed && plugin.auth_supported {
                    tabs.push(PanelTab::Auth);
                }
                tabs.push(PanelTab::Activity);
                if consent.is_none() && !failed && has_pending_consent(plugin) {
                    consent = Some(self.grant_request(plugin.clone(), cx));
                }
                (
                    identity,
                    detail,
                    None,
                    Some(self.live_plugins.clone()),
                    Some(self.controller.port().clone()),
                )
            }
            PanelTarget::Market(entry) => {
                let detail = PluginDetail::from_market(&entry, &translator);
                (entry.plugin_id.clone(), detail, Some(entry), None, None)
            }
        };
        let hide_access = consent.as_ref().is_some_and(|(request, _)| {
            detail
                .permissions
                .iter()
                .all(|permission| request.permissions.contains(permission))
                && detail
                    .network_hosts
                    .iter()
                    .all(|host| request.network_hosts.contains(host))
        });
        let tab = if tabs.contains(&tab) {
            tab
        } else {
            PanelTab::Overview
        };
        let detail = DetailBody::create(detail, translator, live, port, hide_access, window, cx);
        let consent = consent.map(|(request, action)| {
            ConsentSection::create(request, action, self.translator.clone(), window, cx)
        });
        let settings = (tab == PanelTab::Settings)
            .then(|| self.build_settings_section(&identity, window, cx))
            .flatten();
        let auth = (tab == PanelTab::Auth)
            .then(|| self.build_auth_section(&identity, window, cx))
            .flatten();
        let activity =
            (tab == PanelTab::Activity).then(|| self.build_activity_section(&identity, cx));
        let view = cx.entity();
        let panel = PluginPanel::create(
            &view,
            self.translator.clone(),
            PanelParts {
                identity,
                market,
                detail,
                consent,
                tabs,
                tab,
                settings,
                auth,
                activity,
                arm_uninstall,
            },
            cx,
        );
        open_panel_dialog(panel, window, cx);
    }

    /// 已安装插件的详情面板。
    pub(crate) fn show_plugin(
        &mut self,
        identity: String,
        tab: PanelTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_panel(
            PanelRequest {
                target: PanelTarget::Installed(identity),
                tab,
                consent: None,
                arm_uninstall: false,
            },
            window,
            cx,
        );
    }

    /// 设置分区：「插件设置」（插件视图）与「基础设置」（manifest 表单）。
    pub(crate) fn build_settings_section(
        &mut self,
        identity: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<PluginSettingsTabs>> {
        let plugin = self.controller.plugin(identity)?;
        let view = match (self.settings_view(plugin), &self.plugin_view_factory) {
            (Some(decl), Some(factory)) => Some(factory(
                plugin,
                decl,
                None,
                PluginViewSlot::Dialog,
                window,
                cx,
            )),
            _ => None,
        };
        let port = self.controller.port().clone();
        let translator = self.translator.clone();
        // 设置表单刻意保留打开时的快照，避免编辑中途被覆盖。
        let form = (!plugin.settings.is_empty()).then(|| {
            cx.new(|cx| PluginSettingsForm::new(translator.clone(), port, plugin, window, cx))
        });
        Some(cx.new(|_| PluginSettingsTabs::new(translator, view, form)))
    }

    /// 登录分区：插件自绘登录界面（经 `ctx.close()` 自行关闭面板），否则固定登录流程。
    pub(crate) fn build_auth_section(
        &mut self,
        identity: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AuthSection> {
        let plugin = self.controller.plugin(identity)?;
        if let (Some(decl), Some(factory)) = (self.auth_view(plugin), &self.plugin_view_factory) {
            return Some(AuthSection {
                view: factory(plugin, decl, None, PluginViewSlot::Dialog, window, cx),
                session: None,
            });
        }
        let translator = self.translator.clone();
        let port = self.controller.port().clone();
        let identity = plugin.identity.clone();
        let session = cx.new(|cx| PluginAuthDialog::new(translator, port, identity, window, cx));
        Some(AuthSection {
            view: session.clone().into(),
            session: Some(session),
        })
    }

    /// 本插件的操作记录分区。
    pub(crate) fn build_activity_section(
        &mut self,
        identity: &str,
        cx: &mut Context<Self>,
    ) -> Entity<PluginAudit> {
        PluginAudit::create(
            plugin_choices(self.controller.plugins()),
            Some(identity.to_owned()),
            true,
            self.translator.clone(),
            self.controller.port().clone(),
            cx,
        )
    }
}

impl ExtensionsView {
    /// 插件的 settings 位置视图（需要 app 已注入视图工厂且插件已启用）。
    pub(crate) fn settings_view<'a>(
        &self,
        plugin: &'a PluginDto,
    ) -> Option<&'a fluxdown_protocol::PluginViewDeclDto> {
        if self.plugin_view_factory.is_none() || !plugin.enabled {
            return None;
        }
        plugin
            .contributions
            .views
            .iter()
            .find(|view| view.location == "settings")
    }

    /// 插件的 auth 位置视图：插件可用（已启用、已加载、无待授权）、视图工厂已注入，且视图在
    /// 本机可渲染（可移植、NSH 应用，或桌面脚本包在本机）时才接管登录弹窗；否则沿用固定登录流程。
    fn auth_view<'a>(
        &self,
        plugin: &'a PluginDto,
    ) -> Option<&'a fluxdown_protocol::PluginViewDeclDto> {
        if self.plugin_view_factory.is_none()
            || !plugin.enabled
            || plugin.load_status != "Loaded"
            || !plugin.consent_pending.is_empty()
            || !plugin.consent_pending_hosts.is_empty()
        {
            return None;
        }
        plugin
            .contributions
            .views
            .iter()
            .find(|view| view.location == "auth")
            .filter(|view| {
                view.portable
                    || view.nsh.is_some()
                    || view
                        .desktop
                        .as_ref()
                        .zip(plugin.package_dir.as_ref())
                        .is_some_and(|(entry, dir)| {
                            std::path::Path::new(dir).join(&entry.entry).is_file()
                        })
            })
    }

    fn grant_request(
        &self,
        plugin: PluginDto,
        cx: &Context<Self>,
    ) -> (ConsentRequest, ConsentAction) {
        let request = ConsentRequest::for_plugin(&plugin, self.translator.read(cx));
        let action = ConsentAction::Grant {
            port: self.controller.port().clone(),
            plugin: Box::new(plugin),
            live: self.live_plugins.clone(),
        };
        (request, action)
    }

    pub(crate) fn open_consent(
        &mut self,
        plugin: PluginDto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let identity = plugin.identity.clone();
        let consent = self.grant_request(plugin, cx);
        self.open_panel(
            PanelRequest {
                target: PanelTarget::Installed(identity),
                tab: PanelTab::Overview,
                consent: Some(consent),
                arm_uninstall: false,
            },
            window,
            cx,
        );
    }

    /// 安装 / 更新 / 重载成功：等插件列表追上后再判定授权流程。
    fn track_consent(&mut self, identity: String) {
        let confirmed = self.plugins.market_confirmed.remove(&identity);
        self.plugins.awaiting_consent.insert(identity, confirmed);
    }

    /// 列表中已追上、且确有待授权项的插件。
    fn ready_consents(&self) -> Vec<String> {
        self.plugins
            .awaiting_consent
            .keys()
            .filter(|identity| {
                self.controller
                    .plugin(identity)
                    .is_some_and(has_pending_consent)
            })
            .cloned()
            .collect()
    }

    /// 列表整体替换后：已追上且无待授权项（或已不存在）的记录不再等待。
    pub(crate) fn prune_awaiting_consent(&mut self) {
        let controller = &self.controller;
        self.plugins
            .awaiting_consent
            .retain(|identity, _| controller.plugin(identity).is_some_and(has_pending_consent));
    }

    /// 渲染中只读判定；有待处理项时经 `defer_in` 在渲染之外弹窗 / 调用授权。
    pub(crate) fn schedule_ready_consents(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.plugins.awaiting_consent.is_empty()
            || self.controller.is_stale()
            || self.ready_consents().is_empty()
        {
            return;
        }
        cx.defer_in(window, |this, window, cx| {
            this.run_consent_flows(window, cx)
        });
    }

    fn run_consent_flows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for identity in self.ready_consents() {
            let Some(confirmed) = self.plugins.awaiting_consent.remove(&identity) else {
                continue;
            };
            let Some(plugin) = self.controller.plugin(&identity).cloned() else {
                continue;
            };
            let flow = consent_flow(
                &plugin,
                confirmed
                    .as_ref()
                    .map(|(permissions, hosts)| (permissions.as_slice(), hosts.as_slice())),
            );
            match flow {
                ConsentFlow::None => {}
                ConsentFlow::Dialog => self.open_consent(plugin, window, cx),
                ConsentFlow::Direct => self.grant_consent_directly(plugin, window, cx),
            }
        }
        cx.notify();
    }

    /// 用户安装前已确认的集合正好等于待授权项：不再弹窗，直接授权；失败则回落到对话框。
    fn grant_consent_directly(
        &self,
        plugin: PluginDto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let future = grant_plugin_consent(self.controller.port(), &plugin);
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                if let Err(error) = result {
                    let translator = this.translator.read(cx);
                    let detail = error_text(translator, &error);
                    let message =
                        translator.text_with("pluginConsentFailed", &[("message", &detail)]);
                    this.toast_error(message, window, cx);
                    this.open_consent(plugin, window, cx);
                }
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }
}

/// 插件有待授权的权限或网络主机。
pub(crate) fn has_pending_consent(plugin: &PluginDto) -> bool {
    !plugin.consent_pending.is_empty() || !plugin.consent_pending_hosts.is_empty()
}

/// 审计筛选候选：（identity，展示名）。
pub(crate) fn plugin_choices(plugins: &[PluginDto]) -> Vec<(String, String)> {
    plugins
        .iter()
        .map(|plugin| (plugin.identity.clone(), plugin.name.clone()))
        .collect()
}

/// 市场安装链路的目标：插件 id + 目录渠道（决定重新拉哪份目录、调用哪个安装方法）。
#[derive(Clone)]
struct MarketTarget {
    plugin_id: String,
    channel: MarketChannel,
}

/// 安装前重新拉取到的目录（按渠道区分形状）。
enum FetchedCatalog {
    Public(Vec<MarketEntryDto>),
    Private(PrivatePluginListDto),
}

fn parse_market_entries(
    value: serde_json::Value,
) -> Result<Vec<MarketEntryDto>, fluxdown_protocol::RpcErrorData> {
    serde_json::from_value::<Vec<MarketEntryDto>>(value).map_err(|_| {
        fluxdown_protocol::RpcErrorData::new(
            fluxdown_protocol::ApplicationErrorCode::ProtocolIncompatible,
            false,
        )
    })
}

#[cfg(all(test, debug_assertions))]
#[allow(clippy::expect_used)]
mod tests {
    use std::sync::Arc;

    use fluxdown_protocol::{ApplicationErrorCode, ErrorReason, PluginFailureDetail, RpcErrorData};
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{AppContext as _, Modifiers, TestAppContext, px};

    use super::{ExtensionsView, PluginOp};
    use crate::{ExtensionsPort, PortFuture};

    struct OfflinePort;

    impl ExtensionsPort for OfflinePort {
        fn call(&self, _: &'static str, _: serde_json::Value) -> PortFuture<serde_json::Value> {
            Box::pin(async { Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, false)) })
        }

        fn feedback(
            &self,
            _: String,
            _: Option<serde_json::Value>,
        ) -> PortFuture<serde_json::Value> {
            Box::pin(async { Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, false)) })
        }
    }

    #[gpui::test]
    fn market_update_failure_can_be_copied(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
        });
        let translator = I18nCatalog::load_embedded().expect("i18n").translator("en");
        let (root, cx) = cx.add_window_view(|window, cx| {
            let translator = cx.new(|_| translator);
            let view = cx.new(|cx| ExtensionsView::new(translator, Arc::new(OfflinePort), cx));
            gpui_component::Root::new(view, window, cx)
        });
        cx.update(|window, cx| {
            let view = root
                .read(cx)
                .view()
                .clone()
                .downcast::<ExtensionsView>()
                .expect("extensions view");
            view.update(cx, |view, cx| {
                let mut error = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
                    .with_reason(ErrorReason::PluginPackageInvalid);
                error.plugin_detail = Some(PluginFailureDetail::MissingFile {
                    path: "dist/resolve.js".to_owned(),
                });
                view.finish_plugin_op(PluginOp::Update, Err(error), window, cx);
                cx.notify();
            });
        });
        cx.refresh().expect("draw update diagnostic");
        let buttons = cx
            .debug_bounds("plugin-failure-buttons-install")
            .expect("update failure must render copy controls");
        let mut copy = buttons.center();
        copy.x = buttons.origin.x + px(24.);
        cx.simulate_click(copy, Modifiers::default());
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("Update failed: The plugin package is missing “dist/resolve.js”.")
        );
    }
}
