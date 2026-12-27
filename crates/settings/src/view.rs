//! 设置窗口内容：左侧分组导航 + 搜索，右侧「标题 / 面包屑」头部与单列内容区。
//!
//! - 每个分类一个主页面，少用的设置在子页；进入子页从右滑入，返回反向；
//! - 有搜索词时内容区换成跨分类的结果，按所在位置分组，可直接修改；
//! - 上次停留的页面记在设置存储的会话状态里，重新打开窗口时回到那里。

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use fluxdown_ui_components::toast;
use fluxdown_ui_components::{
    ControlExt as _, FluxIcon, Reveal, SlideFrom, SlidingHighlight, color_transition,
    level_transition, nav_icon_color, slide_in, sliding_navigation_button,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{Pane, active_theme};
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Bounds, Context, ElementId, Entity,
    InteractiveElement as _, IntoElement, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, Task, Window, div, point, prelude::FluentBuilder as _,
    px, size,
};
use gpui_component::{
    Icon, WindowExt as _, h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    v_flex,
};
use serde_json::json;

use crate::push_view::WindowAction;
use crate::search::{SettingsTarget, page_path};
use crate::sections::{
    Navigate, SectionContext, about, account, api, appearance, bt, capture, doctor, ed2k,
    extensions, files, general, notify, proxy, shortcuts, sites, speed, tasks,
};
use crate::store::{SettingsErrorKind, SettingsStore};
use crate::ui::{
    CONTENT_MAX_WIDTH, CONTENT_PADDING_LEFT, CONTENT_PADDING_RIGHT, Control, Flash, NavGroup,
    SettingsPage, SettingsRow, SettingsSection, SettingsTab, caption_heading, empty_state,
    meta_text,
};
use crate::version_button::VersionHostAction;

/// 分类导航列宽（与下载侧栏默认宽一致）。
const SIDEBAR_WIDTH: f32 = 200.;
/// 侧栏分组标题占的高度（含与上一组的间隔）。
const NAV_HEADING_HEIGHT: f32 = 34.;
/// 首次打开设置时的分类。
const DEFAULT_PAGE: &str = "general";
/// 上次停留的 `[分类, 子页]`（设置存储的会话状态键）。
const LAST_PLACE: &str = "settings_last_place";
/// BT 主页面与「端口与传输」子页显示监听与映射状态。
const PORT_STATUS_TABS: [&str; 2] = ["", bt::PORT_TAB];
/// BT 端口映射状态的轮询间隔。
const PORT_STATUS_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// 「推介有奖」页的可见性：app 依「已登录 + 设备本地偏好」维护，设置窗口与搜索索引共用。
#[derive(Debug, Default)]
pub struct SlotVisibility {
    visible: bool,
}

impl SlotVisibility {
    #[must_use]
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// 更新可见性；值未变时不通知，避免无谓重绘。
    pub fn set(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible != visible {
            self.visible = visible;
            cx.notify();
        }
    }
}

/// 动态显隐的整页插槽：视图本身 + 控制它是否出现在侧栏 / 搜索里的可见性。
pub struct VisibleSlot {
    pub view: AnyView,
    pub visible: Entity<SlotVisibility>,
}

/// 自管子页的整页插槽（插件）：子页名显示在页标题的面包屑里，写回 `None` 即返回该页首页。
pub struct CrumbSlot {
    pub view: AnyView,
    pub crumb: Entity<Option<SharedString>>,
}

/// 构建页面列表时账户下「推介有奖」子页的取舍：`Hidden` 不出现；`Shown(None)` 仅供搜索索引
/// （没有真实视图）。
pub(crate) enum ReferralPage {
    Hidden,
    Shown(Option<AnyView>),
}

/// app 注入的外部内容与宿主动作：账户 / 推介页与扩展页由对应 capability 提供；活动栏开关由
/// app 的活动栏注册表派生。
#[derive(Default)]
pub struct SettingsContentSlots {
    pub account: Option<AnyView>,
    pub extensions: Option<CrumbSlot>,
    /// 账户下的「推介有奖」子页；不可见时入口、搜索与直达里都不出现。
    pub referral: Option<VisibleSlot>,
    /// 「外观 › 界面布局」里功能入口的开关行，按活动栏自上而下顺序。
    pub activity_bar: Vec<ActivityBarToggle>,
    /// 打开独立的更新窗口（版本信息、更新日志与更新动作）；缺省时「关于」页不显示更新日志按钮。
    pub open_update_prompt: Option<VersionHostAction>,
}

/// 活动栏入口的可见性开关：内置入口绑定云同步偏好，插件动态入口绑定本地 chrome 布局隐藏集。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivityBarToggle {
    /// 内置可选入口：布尔偏好键（缺省视为显示）+ 标题文案键。
    Pref {
        pref_key: &'static str,
        title_key: &'static str,
    },
    /// 插件动态入口：布局条目 id（`plugin:<identity>:<viewId>`）+ 运行期标题与插件名。
    Plugin {
        layout_id: SharedString,
        title: SharedString,
        plugin_name: SharedString,
    },
}

/// 设置能力的顶层页面。
pub struct SettingsView {
    store: Entity<SettingsStore>,
    translator: Entity<Translator>,
    slots: SettingsContentSlots,
    search: Entity<InputState>,
    /// 当前分类。
    page: &'static str,
    /// 当前子页；空串 = 分类主页面。
    tab: &'static str,
    /// 尚未恢复的上次停留位置，首次渲染时对照实际页面解析。
    restore: Option<(String, String)>,
    /// 最近一次换页的滑入方向。
    slide: SlideFrom,
    /// 各页的滚动位置：从子页返回时主页面停在原处。
    scrolls: HashMap<(&'static str, &'static str), ScrollHandle>,
    results_scroll: ScrollHandle,
    /// 待定位的行；行所在页面渲染时转成 [`Flash`]。
    pending_row: Option<(Option<SharedString>, SharedString)>,
    flash: Option<Flash>,
    flash_serial: u64,
    /// 最近一条状态提示：消失时保留文字直到收起动画结束。
    feedback: Option<(SharedString, bool)>,
    /// BT 端口状态可见时的轮询；离开即丢弃（`Task` drop 即取消）。
    port_status_poll: Option<Task<()>>,
}

impl gpui::EventEmitter<crate::DownloadDiagnosticsAction> for SettingsView {}

impl SettingsView {
    /// 创建设置页面，并订阅共享翻译状态与设置存储。
    ///
    /// `store` 由 app 持有并跨窗口复用：设置窗口关闭后防抖中的写回仍会完成，
    /// 快照/事件也持续进入同一存储。
    pub fn new(
        translator: Entity<Translator>,
        store: Entity<SettingsStore>,
        slots: SettingsContentSlots,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 搜索框占位只在创建时取一次文案：直接唤起设置窗口时语言可能尚未从偏好恢复，
        // 语言变化后要同步重设。
        cx.observe_in(&translator, window, |this, translator, window, cx| {
            let placeholder = translator.read(cx).text("settingsSearchHint").to_owned();
            this.search.update(cx, |search, cx| {
                search.set_placeholder(placeholder, window, cx)
            });
            cx.notify();
        })
        .detach();
        cx.observe_in(&store, window, |this, store, window, cx| {
            let snapshot = store.read(cx);
            let translator = this.translator.read(cx);
            let notification = match snapshot.last_error() {
                Some(error)
                    if matches!(
                        error.kind,
                        SettingsErrorKind::GatewayPortInUse
                            | SettingsErrorKind::GatewayRestartFailed
                    ) =>
                {
                    Some(toast::error(
                        translator.text(error.kind.i18n_key()).to_owned(),
                    ))
                }
                None if snapshot.last_notice() == Some("apiServiceRestarted") => {
                    Some(toast::success(translator.text_with(
                        "apiServiceRestarted",
                        &[("port", &snapshot.gateway().port.to_string())],
                    )))
                }
                _ => None,
            };
            if let Some(notification) = notification {
                store.update(cx, |store, cx| store.clear_feedback(cx));
                window.push_notification(notification, cx);
            }
            cx.notify();
        })
        .detach();
        // 站点凭据由新建任务等流程在窗口外写入且无事件推送：每次打开窗口重新加载一次。
        // 系统集成状态上次失败的话，重新打开窗口也给一次重试机会。浏览器扩展可能已在浏览器里
        // 启用 / 移除，同样重新检测（保留旧结果直到新结果到达）。
        store.update(cx, |store, _| {
            store.reset_load("siteAuth");
            store.reset_load(crate::store::drop_folder::LOAD);
            store.reset_load("integration");
            store.reset_load(crate::store::BROWSER_EXTENSION_LOAD);
        });
        cx.on_release(|this: &mut Self, cx: &mut App| {
            this.store
                .update(cx, |store, cx| store.close_download_diagnostics(cx));
        })
        .detach();
        cx.subscribe_in(
            &store,
            window,
            |this, _, target: &SettingsTarget, window, cx| {
                this.reveal(target, window, cx);
            },
        )
        .detach();
        cx.subscribe(
            &store,
            |_, _, action: &crate::DownloadDiagnosticsAction, cx| {
                cx.emit(action.clone());
            },
        )
        .detach();
        cx.subscribe_in(
            &store,
            window,
            |this,
             store,
             request: &crate::store::download_diagnostics::ProxyRequest,
             window,
             cx| {
                if store.read(cx).proxy_current(request) {
                    this.reveal(&SettingsTarget::page("proxy"), window, cx);
                }
            },
        )
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            // SystemTime includes sleep even when a platform executor's timer does not.
            if window.is_window_active() && this.store.read(cx).download_diag.visible {
                cx.notify();
            }
        })
        .detach();
        let placeholder = translator.read(cx).text("settingsSearchHint").to_owned();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        if let Some(slot) = &slots.referral {
            cx.observe(&slot.visible, |_, _, cx| cx.notify()).detach();
        }
        if let Some(slot) = &slots.extensions {
            cx.observe(&slot.crumb, |this, _, cx| {
                // 注入页的子页共用一个滚动容器，换页后从顶部开始。
                this.scrolls.remove(&(extensions::PAGE, ""));
                cx.notify();
            })
            .detach();
        }
        let restore = store.read(cx).transient(LAST_PLACE).and_then(|place| {
            let part = |index| Some(place.get(index)?.as_str()?.to_owned());
            Some((part(0)?, part(1)?))
        });
        Self {
            store,
            translator,
            slots,
            search,
            page: DEFAULT_PAGE,
            tab: "",
            restore,
            slide: SlideFrom::Below,
            scrolls: HashMap::new(),
            results_scroll: ScrollHandle::new(),
            pending_row: None,
            flash: None,
            flash_serial: 0,
            feedback: None,
            port_status_poll: None,
        }
    }

    /// 以宿主当前可用的活动栏入口更新设置项与搜索结果。
    pub fn set_activity_bar(&mut self, toggles: Vec<ActivityBarToggle>, cx: &mut Context<Self>) {
        if self.slots.activity_bar != toggles {
            self.slots.activity_bar = toggles;
            cx.notify();
        }
    }

    #[must_use]
    pub fn store(&self) -> Entity<SettingsStore> {
        self.store.clone()
    }

    fn feedback(&self, cx: &Context<Self>) -> Option<(SharedString, bool)> {
        let store = self.store.read(cx);
        let translator = self.translator.read(cx);
        if let Some(error) = store.last_error() {
            if matches!(
                error.kind,
                SettingsErrorKind::GatewayPortInUse | SettingsErrorKind::GatewayRestartFailed
            ) {
                return None;
            }
            let mut text = translator.text(error.kind.i18n_key()).to_owned();
            if error.kind == SettingsErrorKind::InvalidArgument && !error.detail.is_empty() {
                text.push_str(": ");
                text.push_str(&error.detail);
            }
            return Some((SharedString::from(text), true));
        }
        store
            .last_notice()
            .filter(|key| *key != "apiServiceRestarted")
            .map(|key| (SharedString::from(translator.text(key).to_owned()), false))
    }

    /// 页面内容用来跳到另一页的回调。
    fn navigate(&self, cx: &Context<Self>) -> Navigate {
        let view = cx.entity().downgrade();
        Rc::new(move |target, window, cx| {
            let Ok(()) = view.update(cx, |this, cx| this.reveal(target, window, cx)) else {
                // 设置视图已释放，结束回调，不再更新状态。
                return;
            };
        })
    }

    fn pages(&self, cx: &mut Context<Self>) -> Vec<SettingsPage> {
        let translator = self.translator.read(cx).clone();
        let navigate = self.navigate(cx);
        // 账户页由 app 注入；有账户页才能引导登录。
        let open_account = self.slots.account.is_some().then(|| {
            let navigate = navigate.clone();
            Rc::new(move |window: &mut Window, cx: &mut App| {
                navigate(&SettingsTarget::page("account"), window, cx);
            }) as WindowAction
        });
        let ctx = SectionContext {
            store: &self.store,
            translator: &translator,
            open_update_prompt: self.slots.open_update_prompt.clone(),
            open_account,
            navigate: Some(navigate),
        };
        build_pages(
            &ctx,
            &self.slots.activity_bar,
            self.slots.account.clone(),
            self.slots.extensions.as_ref().map(|slot| slot.view.clone()),
            match &self.slots.referral {
                Some(slot) if slot.visible.read(cx).visible() => {
                    ReferralPage::Shown(Some(slot.view.clone()))
                }
                _ => ReferralPage::Hidden,
            },
            cx,
        )
    }

    #[cfg(target_os = "macos")]
    pub fn reveal_rss_diagnosis(
        &mut self,
        task_id: String,
        created: String,
        current: Entity<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !*current.read(cx) {
            return;
        }
        let observer = cx.observe_in(&current, window, |this, valid, window, cx| {
            if !*valid.read(cx)
                && this.page == doctor::PAGE
                && this
                    .store
                    .read(cx)
                    .download_diag
                    .rss
                    .as_ref()
                    .is_some_and(|origin| origin.current.entity_id() == valid.entity_id())
            {
                window.remove_window();
            }
        });
        self.reveal_download_diagnostics(task_id, window, cx);
        self.store.update(cx, |store, _| {
            store.download_diag.rss = Some(crate::store::download_diagnostics::RssOrigin {
                current,
                created,
                _observer: observer,
            });
        });
    }

    /// 仅接受当前下载主机的任务 ID，不接受云端任务投影。
    pub fn reveal_download_diagnostics(
        &mut self,
        task_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal(&SettingsTarget::page(doctor::PAGE), window, cx);
        self.store.update(cx, |store, cx| {
            store.open_download_diagnostics(Some(task_id), cx)
        });
    }

    /// 定位到设置项：清空搜索并切到目标页面；指向具体行时滚动到该行并短暂高亮。
    pub fn reveal(&mut self, target: &SettingsTarget, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search.read(cx).value().is_empty() {
            self.search
                .update(cx, |search, cx| search.set_value("", window, cx));
        }
        self.open(target.page, target.tab, cx);
        self.pending_row = target.row.clone().map(|row| (target.group.clone(), row));
    }

    /// 换页：同级分类从下方移入，进入子页从右、返回主页面从左。
    fn open(&mut self, page: &'static str, tab: &'static str, cx: &mut Context<Self>) {
        self.restore = None;
        self.pending_row = None;
        self.flash = None;
        if page == extensions::PAGE {
            self.close_extensions_crumb(cx);
        }
        if (self.page, self.tab) != (page, tab) {
            let back = self.page == page && tab.is_empty();
            self.slide = if self.page != page {
                SlideFrom::Below
            } else if back {
                SlideFrom::Left
            } else {
                SlideFrom::Right
            };
            // 返回主页面停在原处，其余页面从顶部开始。
            if !back {
                self.scrolls.remove(&(page, tab));
            }
            self.page = page;
            self.tab = tab;
            self.store.update(cx, |store, cx| {
                // 进入「保存位置」主页时重新读取目录投递状态。
                if page == files::PAGE && tab.is_empty() {
                    store.reset_load(crate::store::drop_folder::LOAD);
                }
                store.set_transient(LAST_PLACE, json!([page, tab]), cx);
            });
        }
        cx.notify();
    }

    /// 插件页回到首页。
    fn close_extensions_crumb(&self, cx: &mut Context<Self>) {
        if let Some(slot) = &self.slots.extensions
            && slot.crumb.read(cx).is_some()
        {
            slot.crumb.update(cx, |crumb, cx| {
                *crumb = None;
                cx.notify();
            });
        }
    }

    /// BT 端口状态可见时每 [`PORT_STATUS_POLL_INTERVAL`] 拉一次，不可见即停。
    /// 重叠请求由 store 的在途标记挡掉。
    fn sync_port_status_poll(&mut self, visible: bool, cx: &mut Context<Self>) {
        if !visible {
            self.port_status_poll = None;
            return;
        }
        if self.port_status_poll.is_some() {
            return;
        }
        let store = self.store.downgrade();
        self.port_status_poll = Some(cx.spawn(async move |_, cx| {
            loop {
                let Ok(()) = store.update(cx, |store, cx| store.load_bt_port_status(cx)) else {
                    // 设置存储已释放，结束轮询。
                    return;
                };
                cx.background_executor()
                    .timer(PORT_STATUS_POLL_INTERVAL)
                    .await;
            }
        }));
    }

    /// `dimmed`：搜索时没有命中的分类变淡。
    fn render_nav_item(
        &self,
        page: &SettingsPage,
        dimmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon_size = active_theme(cx).extended().icon.lg;
        let selected = self.page == page.key;
        let key = page.key;
        let icon_color = color_transition(
            SharedString::from(format!("settings-nav-icon-{key}")),
            nav_icon_color(selected, cx),
            window,
            cx,
        );
        let opacity = level_transition(
            SharedString::from(format!("settings-nav-dim-{key}")),
            if dimmed { 0.4 } else { 1. },
            window,
            cx,
        );
        sliding_navigation_button(
            SharedString::from(format!("settings-nav-{key}")),
            page.title.clone(),
            page.nav_icon().size(icon_size).text_color(icon_color),
            div(),
            selected,
            cx,
        )
        .opacity(opacity)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.reveal(&SettingsTarget::page(key), window, cx);
        }))
    }

    fn render_sidebar(
        &self,
        pages: &[SettingsPage],
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let sidebar_width = theme.text_extent(SIDEBAR_WIDTH);
        let heading_height = theme.text_extent(NAV_HEADING_HEIGHT);
        let row_height = theme.density().nav_row;
        let radius = theme.components().nav_item_radius;
        let extended = theme.extended().clone();
        let chrome = theme.pane(Pane::Chrome);
        // 每行定高、分组标题定高：选中底块的位置直接累加得出，不必等上一帧量尺寸。
        let gap = tokens.spacing.xxs;
        let mut top = px(0.);
        let mut group: Option<NavGroup> = None;
        let mut selected_top = None;
        let mut items: Vec<AnyElement> = Vec::with_capacity(pages.len() + 4);
        for page in pages {
            if group != Some(page.group) {
                group = Some(page.group);
                if let Some(key) = page.group.title_key() {
                    let title = SharedString::from(self.translator.read(cx).text(key).to_owned());
                    items.push(
                        div()
                            .flex_none()
                            .h(heading_height)
                            .flex()
                            .items_end()
                            .px(tokens.spacing.sm)
                            .pb(tokens.spacing.xs)
                            .child(caption_heading(cx).child(title))
                            .into_any_element(),
                    );
                    top += heading_height + gap;
                }
            }
            if page.key == self.page {
                selected_top = Some(top);
            }
            top += row_height + gap;
            let dimmed = !query.is_empty() && !page.has_hits(query);
            items.push(
                self.render_nav_item(page, dimmed, window, cx)
                    .into_any_element(),
            );
        }
        let highlight = selected_top.map(|top| {
            // 列表宽 = 侧栏宽 - 左右内边距 - 右侧描边。
            let width = sidebar_width - tokens.spacing.sm * 2. - px(1.);
            SlidingHighlight::new(
                "settings-nav-highlight",
                Bounds::new(point(px(0.), top), size(width, row_height)),
                extended.colors.nav_selected,
            )
            .radius(radius)
        });

        v_flex()
            .flex_none()
            .w(sidebar_width)
            .h_full()
            .min_h_0()
            .px(tokens.spacing.sm)
            .py(tokens.spacing.md)
            .gap(tokens.spacing.md)
            .bg(chrome)
            .border_r_1()
            .border_color(extended.colors.hairline)
            .child(
                Input::new(&self.search).control(cx).prefix(
                    Icon::new(FluxIcon::Search)
                        .size(extended.icon.md)
                        .text_color(extended.colors.text_tertiary),
                ),
            )
            .child(
                v_flex().flex_1().min_h_0().overflow_y_scrollbar().child(
                    v_flex()
                        .relative()
                        .flex_none()
                        .w_full()
                        .gap(gap)
                        .children(highlight)
                        .children(items),
                ),
            )
    }

    /// 页面标题；子页显示「分类 › 子页」，分类名可点回主页面。
    fn render_header(
        &self,
        page: &SettingsPage,
        tab: &SettingsTab,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let title_style = extended.title;
        let key = page.key;
        let row = h_flex()
            .w_full()
            .min_h(theme.density().control)
            .items_center()
            .gap(tokens.spacing.xs)
            .text_size(title_style.size)
            .line_height(title_style.line_height)
            .font_weight(title_style.weight)
            .text_color(tokens.colors.foreground);
        let injected = (page.key == extensions::PAGE)
            .then(|| self.slots.extensions.as_ref()?.crumb.read(cx).clone())
            .flatten();
        let subpage = injected.or_else(|| (!tab.id.is_empty()).then(|| tab.label.clone()));
        let row = if subpage.is_none() {
            row.child(div().min_w_0().truncate().child(page.title.clone()))
        } else {
            row.child(
                div()
                    .id("settings-crumb")
                    .flex_none()
                    .cursor_pointer()
                    .text_color(tokens.colors.muted_foreground)
                    .hover(move |style| style.text_color(tokens.colors.foreground))
                    .on_click(cx.listener(move |this, _, _, cx| this.open(key, "", cx)))
                    .child(page.title.clone()),
            )
            .child(
                Icon::new(FluxIcon::ChevronRight)
                    .flex_none()
                    .size(extended.icon.md)
                    .text_color(extended.colors.text_tertiary),
            )
            .children(subpage.map(|label| div().min_w_0().truncate().child(label)))
        };
        let action = tab.render_action(cx);
        row.child(div().flex_1()).children(action.map(|action| {
            // 操作按钮用正文字重，不继承标题字号。
            div()
                .flex_none()
                .text_size(tokens.typography.sm.size)
                .line_height(tokens.typography.sm.line_height)
                .font_weight(gpui::FontWeight::NORMAL)
                .child(action)
        }))
    }

    fn render_page(
        &mut self,
        page: &SettingsPage,
        tab: &SettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scroll = self.scrolls.entry((page.key, tab.id)).or_default().clone();
        if let Some((group, row)) = self.pending_row.take()
            && let Some(row) = tab.visible_row(group.as_ref(), &row)
        {
            self.flash_serial += 1;
            self.flash = Some(Flash::new(group, row, self.flash_serial, scroll.clone()));
        }
        let key = format!("{}-{}", page.key, tab.id);
        let max_width = tab.max_width(cx);
        let header = self.render_header(page, tab, cx);
        let header = slide_in(
            SharedString::from(format!("settings-head-{key}")),
            self.slide,
            header,
            cx,
        );
        let fill = tab.fills_height();
        let body = tab.render(&key, self.flash.as_ref(), window, cx);
        let body = slide_in(
            SharedString::from(format!("settings-slide-{key}")),
            self.slide,
            body,
            cx,
        );
        let body = if fill {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px(px(CONTENT_PADDING_LEFT))
                .pb(active_theme(cx).tokens().spacing.lg)
                .child(centered(max_width).h_full().child(body))
                .into_any_element()
        } else {
            scroll_body(
                SharedString::from(format!("settings-body-{key}")),
                &scroll,
                centered(max_width).child(body),
                cx,
            )
        };
        page_frame(centered(max_width).child(header), body, cx)
    }

    /// 跨分类的搜索结果：先列命中的分类，再按所在位置列出命中的设置行。
    fn render_results(
        &self,
        pages: &[SettingsPage],
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().clone();
        let navigate = self.navigate(cx);
        let max_width = Some(theme.text_extent(CONTENT_MAX_WIDTH));
        let mut column = v_flex().w_full().gap(tokens.spacing.xl);
        let mut empty = true;

        let links: Vec<SettingsRow> = pages
            .iter()
            .filter(|page| page.title_matches(query))
            .map(|page| {
                let target = SettingsTarget::page(page.key);
                let navigate = navigate.clone();
                SettingsRow::new(
                    page.title.clone(),
                    Control::link("", move |window, cx| navigate(&target, window, cx)),
                )
            })
            .collect();
        if !links.is_empty() {
            empty = false;
            let section = SettingsSection::new().rows(links);
            column = column.child(section.render("search-pages", 0, window, cx));
        }

        for page in pages {
            for tab in page.tabs() {
                let hits = tab.hits(query);
                let Some(first) = hits.first() else {
                    continue;
                };
                empty = false;
                let target = SettingsTarget {
                    group: first.heading().cloned(),
                    row: first.first_title(),
                    ..SettingsTarget::tab(page.key, tab.id)
                };
                let key = format!("search-{}-{}", page.key, tab.id);
                let navigate = navigate.clone();
                let foreground = tokens.colors.foreground;
                let heading = h_flex()
                    .id(SharedString::from(format!("{key}-path")))
                    .flex_none()
                    .items_center()
                    .gap(tokens.spacing.xxs)
                    .pl(tokens.spacing.lg)
                    .cursor_pointer()
                    .text_size(tokens.typography.xs.size)
                    .line_height(tokens.typography.xs.line_height)
                    .text_color(tokens.colors.muted_foreground)
                    .hover(move |style| style.text_color(foreground))
                    .on_click(move |_, window, cx| navigate(&target, window, cx))
                    .child(page_path(page, tab))
                    .child(Icon::new(FluxIcon::ChevronRight).size(extended.icon.sm));
                let mut group = v_flex()
                    .w_full()
                    .gap(tokens.spacing.sm)
                    .child(h_flex().w_full().child(heading));
                for (index, section) in hits.iter().enumerate() {
                    // 同页的后续分组与上一张卡片拉开，否则标题像挂在上一张卡片上。
                    group = group.child(
                        div()
                            .w_full()
                            .when(index > 0, |this| this.pt(tokens.spacing.md))
                            .child(section.render(&key, index, window, cx)),
                    );
                }
                column = column.child(group);
            }
        }

        let translator = self.translator.read(cx);
        let text = |key: &str| SharedString::from(translator.text(key).to_owned());
        let title = text("setSearchResults");
        if empty {
            column = column.child(empty_state(
                FluxIcon::Search,
                text("setSearchEmpty"),
                text("setSearchEmptyDesc"),
                cx,
            ));
        }
        let title_style = extended.title;
        let header = h_flex()
            .w_full()
            .min_h(active_theme(cx).density().control)
            .text_size(title_style.size)
            .line_height(title_style.line_height)
            .font_weight(title_style.weight)
            .text_color(tokens.colors.foreground)
            .child(title);
        let column = slide_in("settings-results", SlideFrom::Below, column, cx);
        let body = scroll_body(
            "settings-body-search".into(),
            &self.results_scroll,
            centered(max_width).child(column),
            cx,
        );
        page_frame(centered(max_width).child(header), body, cx)
    }

    /// 首次渲染恢复上次停留的页面；当前页已不存在（如登出后「推介有奖」消失）时退回主页面。
    fn settle_place(&mut self, pages: &[SettingsPage]) {
        if let Some((page, tab)) = self.restore.take()
            && let Some(page) = pages.iter().find(|entry| entry.key == page)
        {
            self.page = page.key;
            self.tab = page
                .tabs()
                .iter()
                .find(|entry| entry.id == tab)
                .map_or("", |entry| entry.id);
        }
        match pages.iter().find(|page| page.key == self.page) {
            Some(page) => {
                if !page.tabs().iter().any(|tab| tab.id == self.tab) {
                    self.tab = "";
                }
            }
            None => {
                self.page = DEFAULT_PAGE;
                self.tab = "";
            }
        }
    }
}

/// 内容居中并限宽；`None` = 占满。
fn centered(max_width: Option<gpui::Pixels>) -> gpui::Div {
    div()
        .w_full()
        .mx_auto()
        .when_some(max_width, |this, width| this.max_w(width))
}

/// 头部 + 内容。
fn page_frame(header: gpui::Div, body: AnyElement, cx: &App) -> AnyElement {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .bg(theme.pane(Pane::Surface))
        .child(
            div()
                .w_full()
                .flex_none()
                .pl(px(CONTENT_PADDING_LEFT))
                .pr(px(CONTENT_PADDING_RIGHT))
                .pt(tokens.spacing.lg)
                .pb(tokens.spacing.md)
                .child(header),
        )
        .child(body)
        .into_any_element()
}

/// 带滚动条的内容区。
fn scroll_body(
    id: SharedString,
    scroll: &ScrollHandle,
    content: gpui::Div,
    cx: &App,
) -> AnyElement {
    let tokens = active_theme(cx).tokens();
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(
            div()
                .id(ElementId::from(id))
                .size_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(
                    div()
                        .w_full()
                        .pl(px(CONTENT_PADDING_LEFT))
                        .pr(px(CONTENT_PADDING_RIGHT))
                        .pt(tokens.spacing.xs)
                        .pb(tokens.spacing.xl)
                        .child(content),
                ),
        )
        .vertical_scrollbar(scroll)
        .into_any_element()
}

/// 全部设置分类页（设置窗口渲染与搜索索引共用同一份构建）。
pub(crate) fn build_pages(
    ctx: &SectionContext,
    activity_bar: &[ActivityBarToggle],
    account: Option<AnyView>,
    extensions: Option<AnyView>,
    referral: ReferralPage,
    cx: &mut App,
) -> Vec<SettingsPage> {
    vec![
        account::page(ctx, account, referral),
        general::page(ctx, cx),
        appearance::page(ctx, activity_bar, cx),
        notify::page(ctx),
        shortcuts::page(ctx, cx),
        capture::page(ctx, cx),
        tasks::page(ctx, cx),
        files::page(ctx, cx),
        speed::page(ctx, cx),
        proxy::page(ctx, cx),
        sites::page(ctx, cx),
        bt::page(ctx, cx),
        ed2k::page(ctx, cx),
        extensions::page(ctx, extensions),
        api::page(ctx, cx),
        doctor::page(ctx, cx),
        about::page(ctx, cx),
    ]
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let surface = theme.pane(Pane::Surface);
        let query = self.search.read(cx).value().trim().to_lowercase();
        let pages = self.pages(cx);
        self.settle_place(&pages);

        let feedback = self.feedback(cx);
        let feedback_level = level_transition(
            "settings-feedback-level",
            if feedback.is_some() { 1. } else { 0. },
            window,
            cx,
        );
        if feedback.is_some() || feedback_level == 0. {
            self.feedback = feedback;
        }
        let port_status_visible =
            query.is_empty() && self.page == "bt" && PORT_STATUS_TABS.contains(&self.tab);
        self.sync_port_status_poll(port_status_visible, cx);
        // 下载诊断只在诊断页或命中它的搜索结果可见时保持打开。
        let doctor_visible = self.page == doctor::PAGE
            || (!query.is_empty()
                && pages
                    .iter()
                    .any(|page| page.key == doctor::PAGE && page.has_hits(&query)));
        if doctor_visible != self.store.read(cx).download_diag.visible {
            // 渲染期不写 entity：延后切换，并按届时状态复核。
            let store = self.store.clone();
            cx.defer(move |cx| {
                store.update(cx, |store, cx| {
                    if doctor_visible == store.download_diag.visible {
                        return;
                    }
                    if doctor_visible {
                        store.open_download_diagnostics(None, cx);
                    } else {
                        store.close_download_diagnostics(cx);
                    }
                });
            });
        }

        let content = if query.is_empty() {
            let place = pages
                .iter()
                .find(|page| page.key == self.page)
                .and_then(|page| page.tab_or_main(self.tab).map(|tab| (page, tab)));
            match place {
                Some((page, tab)) => self.render_page(page, tab, window, cx),
                None => div().flex_1().bg(surface).into_any_element(),
            }
        } else {
            self.render_results(&pages, &query, window, cx)
        };

        // 外壳不铺内容面（`content_paints_panes`）：侧栏 chrome、内容面各自着色一次。
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .when_some(self.feedback.clone(), |this, (text, is_error)| {
                this.child(Reveal::new(
                    "settings-feedback",
                    feedback_level,
                    meta_text(cx)
                        .w_full()
                        .bg(surface)
                        .px(px(CONTENT_PADDING_LEFT))
                        .py(tokens.spacing.sm)
                        .opacity(feedback_level)
                        .when(is_error, |this| this.text_color(tokens.colors.destructive))
                        .child(text),
                ))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .items_stretch()
                    .child(self.render_sidebar(&pages, &query, window, cx))
                    .child(content),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollDelta,
        ScrollEvent, Styled as _, TestAppContext, Window, div, point, px,
    };
    use gpui_component::{scroll::ScrollableElement as _, v_flex};

    struct Panels;

    impl Render for Panels {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                v_flex()
                    .w(px(400.))
                    .h(px(300.))
                    .child(
                        v_flex()
                            .w(px(150.))
                            .h(px(80.))
                            .flex_shrink_0()
                            .child(div().h(px(400.)).debug_selector(|| "inner-content".into()))
                            .overflow_y_scrollbar()
                            .scroll_bounce(false),
                    )
                    .child(
                        div()
                            .h(px(900.))
                            .flex_shrink_0()
                            .debug_selector(|| "outer-content".into()),
                    )
                    .overflow_y_scrollbar()
                    .scroll_bounce(false),
            )
        }
    }

    #[gpui::test]
    fn page_wheel_uses_the_hovered_settings_panel(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Panels);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let inner = cx.debug_bounds("inner-content").unwrap().top();
        let outer = cx.debug_bounds("outer-content").unwrap().top();
        for (x, expected_inner, expected_outer) in [(60., 80., 0.), (260., 380., 300.)] {
            cx.simulate_event(ScrollEvent {
                position: point(px(x), px(40.)),
                delta: ScrollDelta::Pages(point(0., -1.)),
                ..Default::default()
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(
                cx.debug_bounds("outer-content").unwrap().top(),
                outer - px(expected_outer)
            );
            if expected_outer == 0. {
                assert_eq!(
                    cx.debug_bounds("inner-content").unwrap().top(),
                    inner - px(expected_inner)
                );
            }
        }
    }
}
