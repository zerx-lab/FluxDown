//! 插件、插件市场与受管组件（ffmpeg / yt-dlp）capability。

mod components;
mod controller;
mod list_motion;
mod market;
mod pages;
mod ui;

use std::{future::Future, pin::Pin, rc::Rc, sync::Arc};

use fluxdown_protocol::{
    AgentEvent, AgentSnapshot, ApplicationErrorCode, ErrorReason, PluginFailureDetail,
    RpcErrorData, ServiceEvent,
};
use fluxdown_ui_components::{SlideFrom, slide_in, toast};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement,
    Render, SharedString, Styled, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{WindowExt as _, v_flex};

use components::{plugin_audit::PluginAudit, plugin_live::LivePlugins};
use controller::{COMPONENT_KINDS, component_slot};
pub use controller::{ExtensionsController, ExtensionsSignal};
use pages::{
    managed_components::{ComponentMirrorUi, ComponentUi},
    plugins::{PluginsUi, plugin_choices},
};

pub type PortFuture<T> = Pin<Box<dyn Future<Output = Result<T, RpcErrorData>> + Send + 'static>>;

/// 插件视图的承载位置：宿主（app）据此决定视图的 `ViewContainer`（能否关闭承载它的容器）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginViewSlot {
    /// 当前窗口里最上层的对话框；插件请求关闭（`ctx.close()` / `fluxdown.close()`）即关闭它。
    Dialog,
}

/// 由 app 注入的插件视图工厂：`(插件, 视图声明, 任务 id, 承载位置, window, cx)` → 视图。
/// 插件详情面板的设置与登录分区用它渲染 `location == "settings"` / `"auth"` 的视图。
pub type PluginViewFactory = Rc<
    dyn Fn(
        &fluxdown_protocol::PluginDto,
        &fluxdown_protocol::PluginViewDeclDto,
        Option<String>,
        PluginViewSlot,
        &mut Window,
        &mut App,
    ) -> AnyView,
>;

pub trait ExtensionsPort: Send + Sync {
    fn call(
        &self,
        method: &'static str,
        params: serde_json::Value,
    ) -> PortFuture<serde_json::Value>;

    fn feedback(
        &self,
        identity: String,
        report: Option<serde_json::Value>,
    ) -> PortFuture<serde_json::Value>;
}

/// 插件设置页当前显示的页面。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtensionsPage {
    Home,
    Market,
    /// 默认插件（按网站）。
    Sites,
    Components,
    /// 操作记录。
    Activity,
}

pub struct ExtensionsView {
    translator: Entity<Translator>,
    controller: ExtensionsController,
    page: ExtensionsPage,
    /// 当前子页名，由宿主显示在页标题里；宿主写回 `None` 即返回首页。
    crumb: Entity<Option<SharedString>>,
    /// 进入页面时的滑入方向；首次显示不播放。
    page_motion: Option<SlideFrom>,
    /// 换页计数：滑入动画按它重新播放。
    page_seq: usize,
    /// 操作记录子页打开期间的视图。
    activity: Option<Entity<PluginAudit>>,
    last_error: Option<String>,
    plugins: PluginsUi,
    components: [ComponentUi; 2],
    component_mirror: ComponentMirrorUi,
    plugin_view_factory: Option<PluginViewFactory>,
    /// 打开中的插件对话框跟随的实时插件列表。
    live_plugins: Entity<LivePlugins>,
}

/// 需要宿主（app）完成的动作：capability 不直接开窗。
#[derive(Clone, Debug)]
pub enum ExtensionsEvent {
    /// 打开插件某个视图的桌面界面（`contributes.views[].desktop`，window 位置）。
    OpenPluginView {
        plugin: Box<fluxdown_protocol::PluginDto>,
        view: String,
    },
    /// 打开账户页（专属插件区的登录入口；登录页由宿主决定）。
    OpenAccount,
}

impl EventEmitter<ExtensionsEvent> for ExtensionsView {}

impl ExtensionsView {
    pub fn new(
        translator: Entity<Translator>,
        port: Arc<dyn ExtensionsPort>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&translator, |this, _, cx| {
            this.sync_crumb(cx);
            cx.notify();
        })
        .detach();
        let crumb = cx.new(|_| None);
        cx.observe(&crumb, |this, crumb, cx| {
            if crumb.read(cx).is_none() {
                this.show_page(ExtensionsPage::Home, cx);
            }
        })
        .detach();
        Self {
            translator,
            controller: ExtensionsController::new(port),
            page: ExtensionsPage::Home,
            crumb,
            page_motion: None,
            page_seq: 0,
            activity: None,
            last_error: None,
            plugins: PluginsUi::default(),
            components: [ComponentUi::default(), ComponentUi::default()],
            component_mirror: ComponentMirrorUi::default(),
            plugin_view_factory: None,
            live_plugins: cx.new(|_| LivePlugins::default()),
        }
    }

    /// 把控制器的最新插件列表推给已打开的对话框；断连期间列表不可信，保持上一份已知状态。
    fn sync_live_plugins(&self, cx: &mut Context<Self>) {
        let stale = self.controller.is_stale();
        self.live_plugins.update(cx, |live, cx| {
            live.replace(self.controller.plugins(), stale, cx);
        });
    }

    /// 注入插件视图工厂（app 在装配时调用）。
    pub fn set_plugin_view_factory(&mut self, factory: PluginViewFactory, cx: &mut Context<Self>) {
        self.plugin_view_factory = Some(factory);
        cx.notify();
    }

    pub fn replace_snapshot(&mut self, snapshot: &AgentSnapshot, cx: &mut Context<Self>) {
        self.last_error = None;
        self.controller.replace_snapshot(snapshot);
        self.prune_awaiting_consent();
        self.invalidate_site_defaults();
        self.sync_live_plugins(cx);
        self.plugins
            .market
            .favorites
            .observe_session(snapshot.session.is_some());
        self.plugins
            .private
            .observe_session(snapshot.session.is_some());
        cx.notify();
    }

    pub fn apply_event(&mut self, event: &ServiceEvent, cx: &mut Context<Self>) {
        let relevant = ExtensionsController::affects_view(event);
        match self.controller.apply_event(event) {
            Some(ExtensionsSignal::ComponentProgress {
                kind,
                downloaded_bytes,
                total_bytes,
            }) => {
                let ui = &mut self.components[component_slot(kind)];
                ui.installing = true;
                ui.downloaded_bytes = downloaded_bytes;
                ui.total_bytes = total_bytes;
            }
            Some(ExtensionsSignal::ComponentResult { kind, ok, message }) => {
                let ui = &mut self.components[component_slot(kind)];
                ui.last_result = Some((ok, message));
                // 非本视图发起的安装（如 Web UI）：结果到达即结束进度展示。
                if !ui.install_pending {
                    ui.installing = false;
                }
            }
            // 熔断提示由 app 层全局弹出；本视图只刷新列表（控制器已更新本地状态）。
            Some(ExtensionsSignal::PluginAutoDisabled { .. }) => self.sync_live_plugins(cx),
            None => {}
        }
        // 登录 / 登出以增量事件到达：刷新收藏（星标、「我的收藏」）无需重进设置页。
        let session_changed = match event {
            ServiceEvent::Agent(AgentEvent::SessionChanged(session)) => {
                let signed_in = session.is_some();
                let favorites = self.plugins.market.favorites.observe_session(signed_in);
                // 专属插件目录随登录态一起失效；两者各自记录登录态，不能短路。
                let private = self.plugins.private.observe_session(signed_in);
                favorites || private
            }
            _ => false,
        };
        if ExtensionsController::replaces_plugins(event) {
            self.prune_awaiting_consent();
            self.invalidate_site_defaults();
            self.sync_live_plugins(cx);
        }
        let cleared_error = !self.controller.is_stale() && self.last_error.take().is_some();
        // 无关事件（如下载进度帧）不重绘，保住 retained 渲染的复用。
        if relevant || cleared_error || session_changed {
            cx.notify();
        }
    }

    pub fn mark_stale(&mut self, cx: &mut Context<Self>) {
        self.last_error = Some(
            self.translator
                .read(cx)
                .text("localServiceDisconnected")
                .to_owned(),
        );
        self.controller.mark_stale();
        self.sync_live_plugins(cx);
        cx.notify();
    }

    fn show_page(&mut self, page: ExtensionsPage, cx: &mut Context<Self>) {
        if self.page == page {
            return;
        }
        self.page = page;
        self.page_motion = Some(if page == ExtensionsPage::Home {
            SlideFrom::Left
        } else {
            SlideFrom::Right
        });
        self.page_seq = self.page_seq.wrapping_add(1);
        self.activity = (page == ExtensionsPage::Activity).then(|| {
            PluginAudit::create(
                plugin_choices(self.controller.plugins()),
                None,
                false,
                self.translator.clone(),
                self.controller.port().clone(),
                cx,
            )
        });
        // 每次进入默认插件子页都重新读取（下载过程中可能新增自动记录）。
        if page == ExtensionsPage::Sites {
            self.invalidate_site_defaults();
        }
        self.sync_crumb(cx);
        cx.notify();
    }

    /// 当前子页名（见 [`Self::crumb`] 字段），供宿主拼进页标题。
    #[must_use]
    pub fn crumb(&self) -> Entity<Option<SharedString>> {
        self.crumb.clone()
    }

    fn sync_crumb(&self, cx: &mut Context<Self>) {
        let key = match self.page {
            ExtensionsPage::Home => None,
            ExtensionsPage::Market => Some("marketSectionTitle"),
            ExtensionsPage::Sites => Some("pluginHubSites"),
            ExtensionsPage::Components => Some("settingsCatComponents"),
            ExtensionsPage::Activity => Some("pluginActivityTitle"),
        };
        let label =
            key.map(|key| SharedString::from(self.translator.read(cx).text(key).to_owned()));
        self.crumb.update(cx, |crumb, cx| {
            if *crumb != label {
                *crumb = label;
                cx.notify();
            }
        });
    }

    pub(crate) fn toast_success(
        &self,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.push_notification(toast::success(message), cx);
    }

    pub(crate) fn toast_error(&self, message: String, window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(toast::error(message).autohide(false), cx);
    }
}

/// agent 端口不透传服务端 message：有细分原因时按原因给出可操作文案，否则按码映射通用文案。
pub(crate) fn error_text(translator: &Translator, error: &RpcErrorData) -> String {
    // 脚本自己抛出的原因是写给用户看的；被中止（超时、内存超限）时错误码是 `Internal`。
    if let (
        ApplicationErrorCode::InvalidArgument,
        Some(PluginFailureDetail::ScriptError { message }),
    ) = (error.code, &error.plugin_detail)
        && !message.is_empty()
    {
        return message.clone();
    }
    let reason_key = error.reason.and_then(|reason| match reason {
        ErrorReason::MarketUnreachable => Some("pluginErrorMarketUnreachable"),
        ErrorReason::MarketIndexInvalid => Some("pluginErrorMarketIndexInvalid"),
        ErrorReason::MarketIndexRollback => Some("pluginErrorMarketIndexRollback"),
        ErrorReason::PluginNotInMarket => Some("pluginErrorNotInMarket"),
        ErrorReason::PluginYanked => Some("pluginErrorYanked"),
        ErrorReason::PluginDownloadFailed => Some("pluginErrorDownloadFailed"),
        ErrorReason::PluginPackageTooLarge => Some("pluginErrorPackageTooLarge"),
        ErrorReason::PluginPackageInvalid => Some("pluginErrorPackageInvalid"),
        ErrorReason::MarketVersionChanged => Some("pluginErrorMarketVersionChanged"),
        // 账户 / 远程任务 / 局域网配对等其他能力的原因不在插件页展示，退回按码的通用文案。
        _ => None,
    });
    let key = reason_key.unwrap_or(match error.code {
        ApplicationErrorCode::Unavailable | ApplicationErrorCode::Timeout => {
            "localServiceDisconnected"
        }
        ApplicationErrorCode::InvalidArgument | ApplicationErrorCode::NotFound => {
            "localServiceInvalidArgument"
        }
        ApplicationErrorCode::Conflict => "localServiceConflict",
        ApplicationErrorCode::Unsupported => "settingsUnsupportedOnPlatform",
        ApplicationErrorCode::ProtocolIncompatible
        | ApplicationErrorCode::Unauthorized
        | ApplicationErrorCode::Cancelled
        | ApplicationErrorCode::Internal => "localServiceActionFailed",
    });
    translator.text(key).to_owned()
}

fn plugin_detail_text(translator: &Translator, detail: &PluginFailureDetail) -> Option<String> {
    use PluginFailureDetail as Detail;

    let key = match detail {
        Detail::ManifestUnreadable => "pluginDiagnosticManifestUnreadable",
        Detail::ManifestUnknownField => "pluginDiagnosticManifestUnknownField",
        Detail::ManifestJsonInvalid => "pluginDiagnosticManifestJsonInvalid",
        Detail::ManifestIdentityInvalid => "pluginDiagnosticManifestIdentityInvalid",
        Detail::ManifestNameMissing => "pluginDiagnosticManifestNameMissing",
        Detail::ManifestVersionInvalid => "pluginDiagnosticManifestVersionInvalid",
        Detail::ManifestMinAppVersionInvalid => "pluginDiagnosticManifestMinAppVersionInvalid",
        Detail::ManifestUnknownPermission => "pluginDiagnosticManifestUnknownPermission",
        Detail::ManifestAuthPermissionMissing => "pluginDiagnosticManifestAuthPermissionMissing",
        Detail::ScriptCompileFailed => "pluginDiagnosticScriptCompileFailed",
        Detail::ScriptCompileFailedAt { line, column } => {
            return Some(translator.text_with(
                "pluginDiagnosticScriptCompileFailedAt",
                &[("line", &line.to_string()), ("column", &column.to_string())],
            ));
        }
        Detail::MissingFile { path } => {
            return Some(translator.text_with("pluginDiagnosticMissingFile", &[("path", path)]));
        }
        Detail::LoadFailed => "pluginDiagnosticLoadFailed",
        Detail::NotDevPlugin => "pluginDiagnosticNotDevPlugin",
        Detail::ScriptError { .. } | Detail::Unknown => return None,
    };
    Some(translator.text(key).to_owned())
}

impl Render for ExtensionsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 安装 / 更新后的授权流程在任何子页都要接着走。
        self.schedule_ready_consents(window, cx);
        let body = match self.page {
            ExtensionsPage::Home => Some(self.render_home(window, cx).into_any_element()),
            ExtensionsPage::Market => Some(self.render_market_page(window, cx).into_any_element()),
            ExtensionsPage::Sites => Some(self.render_site_defaults(window, cx).into_any_element()),
            ExtensionsPage::Components => {
                Some(self.render_components(window, cx).into_any_element())
            }
            ExtensionsPage::Activity => self.activity.clone().map(IntoElement::into_any_element),
        };
        let tokens = active_theme(cx).tokens();
        let (spacing, typography, destructive) = (
            tokens.spacing,
            tokens.typography.xs,
            tokens.colors.destructive,
        );
        let content = v_flex()
            .w_full()
            .gap(spacing.md)
            .when_some(self.last_error.clone(), |this, error| {
                this.child(
                    div()
                        .text_size(typography.size)
                        .line_height(typography.line_height)
                        .text_color(destructive)
                        .child(error),
                )
            })
            .children(body);
        match self.page_motion {
            Some(from) => slide_in(
                SharedString::from(format!("plugin-page:{}", self.page_seq)),
                from,
                content,
                cx,
            )
            .into_any_element(),
            None => content.into_any_element(),
        }
    }
}

/// 组件 UI 状态数组的固定顺序与 [`COMPONENT_KINDS`] 对齐。
const _: () = assert!(COMPONENT_KINDS.len() == 2);
