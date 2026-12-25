use std::{collections::HashSet, rc::Rc};

use fluxdown_ui_components::{
    FluxIcon, SidebarState, sidebar_toggle_button, toolbar_action_button, tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{Pane, active_theme, backdrop_image};
use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, AppContext as _, Bounds, Context, DragMoveEvent,
    Empty, Entity, FocusHandle, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ObjectFit, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled, StyledImage as _, Window, div, img, point, px, size,
};
use gpui_component::{Icon, TitleBar, h_flex, menu::AppMenuBar, v_flex};
use serde_json::Value;

use crate::assets::app_logo_source;
use crate::chrome::{ACTIVITY_BUTTON_SIZE, LayoutChangeHandler, ShellChrome, ShellWidget};
use crate::entrance::{Entrance, Region};
use crate::window_controls::CustomTitleBar;
use crate::{ChromeFamilies, ChromeItemSpec, ChromeLayout, ChromeZone};

/// 动态（插件）路由 id 的固定前缀；只有该前缀的路由由 [`ShellView::set_dynamic_routes`] 管理。
pub const DYNAMIC_ROUTE_PREFIX: &str = "plugin:";

/// shell 路由的稳定标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RouteId(SharedString);

impl RouteId {
    /// 创建稳定路由标识。
    pub const fn new(value: &'static str) -> Self {
        Self(SharedString::new_static(value))
    }

    /// 插件视图路由：`plugin:<identity>:<view>`。
    #[must_use]
    pub fn plugin(identity: &str, view: &str) -> Self {
        Self(SharedString::from(format!(
            "{DYNAMIC_ROUTE_PREFIX}{identity}:{view}"
        )))
    }

    /// 标识字符串，同时是 chrome 布局里的条目 id。
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_ref()
    }

    /// 是否为动态（插件）路由。
    #[must_use]
    pub fn is_dynamic(&self) -> bool {
        self.as_str().starts_with(DYNAMIC_ROUTE_PREFIX)
    }
}

/// 路由在活动栏中的标签：i18n 键或原文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellLabel {
    Key(&'static str),
    Text(SharedString),
}

/// 宿主托管条目的可见性（区分「偏好关闭」与「能力不可用」）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EntryVisibility {
    /// 正常显示（忽略本地 `chrome_layout.hidden` 中的历史残留）。
    #[default]
    Visible,
    /// 被宿主开关隐藏：非编辑态不显示；编辑态变淡显示，点眼睛经宿主回调切回显示。
    Hidden,
    /// 功能不可用（如云端门控关闭）：非编辑态与编辑态均不显示。
    Unavailable,
}

/// 宿主托管条目在自定义布局里切换显隐时的回调：入参为 `(布局条目 id, 是否显示, cx)`。
pub type EntryVisibilityHandler = Rc<dyn Fn(&str, bool, &mut App)>;

/// 由应用装配并注入 shell 的路由元数据与页面内容。
pub struct ShellRoute {
    pub(crate) id: RouteId,
    pub(crate) button_id: SharedString,
    pub(crate) tooltip_id: SharedString,
    pub(crate) label: ShellLabel,
    pub(crate) icon: Icon,
    view: AnyView,
    /// 路由活跃时渲染在统一顶栏中的插槽（靠右内容由插槽自己排布）。
    title_bar: Option<AnyView>,
    /// 页面独立侧栏状态；由 shell 统一提供顶栏收起 / 展开入口。
    sidebar: Option<Entity<SidebarState>>,
    /// 宿主开关托管状态；`None` 表示普通条目（显隐完全由本地布局 `hidden` 控制）。
    pub(crate) host_visibility: Option<EntryVisibility>,
    /// `navigate` 切到本路由时调用（经 `cx.defer`，不会重入 shell）。
    on_activate: Option<ShellActionHandler>,
}

impl ShellRoute {
    /// 创建一条 shell 路由；默认固定显示（非可选、可见）。
    pub fn new(
        id: RouteId,
        button_id: &'static str,
        tooltip_id: &'static str,
        label_key: &'static str,
        icon: Icon,
        view: AnyView,
    ) -> Self {
        Self {
            id,
            button_id: SharedString::new_static(button_id),
            tooltip_id: SharedString::new_static(tooltip_id),
            label: ShellLabel::Key(label_key),
            icon,
            view,
            title_bar: None,
            sidebar: None,
            host_visibility: None,
            on_activate: None,
        }
    }

    /// 创建插件视图路由（`id` 须以 `plugin:` 开头），标签为原文，图标由 app 按插件声明给出。
    pub fn plugin(id: RouteId, label: SharedString, icon: Icon, view: AnyView) -> Self {
        let button_id = SharedString::from(format!("activity-{}", id.as_str()));
        let tooltip_id = SharedString::from(format!("activity-{}-tooltip", id.as_str()));
        Self {
            id,
            button_id,
            tooltip_id,
            label: ShellLabel::Text(label),
            icon,
            view,
            title_bar: None,
            sidebar: None,
            host_visibility: None,
            on_activate: None,
        }
    }

    /// 路由被导航激活时的回调（在 `cx.defer` 中执行）。
    pub fn on_activate(mut self, handler: ShellActionHandler) -> Self {
        self.on_activate = Some(handler);
        self
    }

    /// 为该路由挂载统一顶栏插槽：路由活跃时 shell 在标题栏中渲染它。
    ///
    /// 插槽内可交互元素须自行拦截左键 `mouse_down` 冒泡，空白处保持窗口拖拽 / 双击。
    pub fn with_title_bar(mut self, view: impl Into<AnyView>) -> Self {
        self.title_bar = Some(view.into());
        self
    }

    /// 为有侧边菜单的路由登记共享侧栏状态；按钮位置与行为由 shell 统一管理。
    pub fn with_sidebar(mut self, sidebar: Entity<SidebarState>) -> Self {
        self.sidebar = Some(sidebar);
        self
    }

    pub(crate) fn is_visible(&self) -> bool {
        !matches!(
            self.host_visibility,
            Some(EntryVisibility::Hidden | EntryVisibility::Unavailable)
        )
    }
}

pub(crate) type ShellActionHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// 活动栏动作的呈现：标准图标按钮、右侧面板开关，或由 app 注入的自绘视图（如账户头像）。
pub(crate) enum ShellActionContent {
    Button {
        tooltip_id: &'static str,
        icon: Box<Icon>,
        handler: ShellActionHandler,
    },
    /// 开关 [`ShellView::with_side_panel`] 注入的右侧面板；面板打开时呈选中态。
    SidePanelToggle {
        tooltip_id: &'static str,
        icon: Box<Icon>,
    },
    /// 自绘视图自带悬浮提示与点击行为；shell 只提供按钮位。
    View(AnyView),
}

/// 动作按钮右上角状态圆点的判定闭包。
type ActionIndicator = Rc<dyn Fn(&App) -> bool>;

/// 由应用装配并注入 shell 的窗口级动作（默认摆在活动栏底部，可经布局移动）。
pub struct ShellAction {
    pub(crate) button_id: &'static str,
    /// chrome 布局里的条目 id；缺省同 `button_id`。
    pub(crate) layout_id: &'static str,
    /// 悬浮提示 / 编辑模式拖拽预览的文案键。
    pub(crate) label_key: &'static str,
    pub(crate) content: ShellActionContent,
    /// 宿主开关托管状态；`None` 表示普通条目（显隐完全由本地布局 `hidden` 控制）。
    pub(crate) host_visibility: Option<EntryVisibility>,
    /// 按钮右上角的状态圆点（如「有待处理事项」）；只读实体 / 全局状态，刷新靠 app 对数据源
    /// `cx.observe` 后 `shell.notify`，渲染期不写状态。
    pub(crate) indicator: Option<ActionIndicator>,
}

impl ShellAction {
    /// 创建不切换主内容路由的动作；默认固定显示（非可选、可见）。
    pub fn new(
        button_id: &'static str,
        tooltip_id: &'static str,
        label_key: &'static str,
        icon: Icon,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            button_id,
            layout_id: button_id,
            label_key,
            content: ShellActionContent::Button {
                tooltip_id,
                icon: Box::new(icon),
                handler: Rc::new(handler),
            },
            host_visibility: None,
            indicator: None,
        }
    }

    /// 以自绘视图占据一个按钮位（[`ShellView::ACTION_BUTTON_SIZE`] 见方，居中摆放）。
    /// 视图自行观察数据源并 notify，shell 不重建它。
    pub fn view(button_id: &'static str, label_key: &'static str, view: AnyView) -> Self {
        Self {
            button_id,
            layout_id: button_id,
            label_key,
            content: ShellActionContent::View(view),
            host_visibility: None,
            indicator: None,
        }
    }

    /// 右侧面板开关：点击开关面板，面板打开时按钮呈选中态。
    pub fn side_panel_toggle(
        button_id: &'static str,
        tooltip_id: &'static str,
        label_key: &'static str,
        icon: Icon,
    ) -> Self {
        Self {
            button_id,
            layout_id: button_id,
            label_key,
            content: ShellActionContent::SidePanelToggle {
                tooltip_id,
                icon: Box::new(icon),
            },
            host_visibility: None,
            indicator: None,
        }
    }

    /// 设置 chrome 布局里的条目 id。
    pub fn layout_id(mut self, layout_id: &'static str) -> Self {
        self.layout_id = layout_id;
        self
    }

    /// 按钮右上角的状态圆点：闭包返回 `true` 时显示。闭包只读实体 / 全局状态；
    /// 状态变化后由 app 调 `ShellView` 的 `notify` 触发重绘。
    #[must_use]
    pub fn indicator(mut self, indicator: impl Fn(&App) -> bool + 'static) -> Self {
        self.indicator = Some(Rc::new(indicator));
        self
    }
}

/// 右侧面板默认宽度与可拖动范围；主区始终至少保留 [`SIDE_PANEL_MAIN_MIN_WIDTH`]。
const SIDE_PANEL_WIDTH: Pixels = px(400.);
const SIDE_PANEL_MIN_WIDTH: Pixels = px(320.);
const SIDE_PANEL_MAX_WIDTH: Pixels = px(720.);
const SIDE_PANEL_MAIN_MIN_WIDTH: Pixels = px(360.);
/// 面板左缘拖动调宽的命中区宽度（骑在分界线上）。
const SIDE_PANEL_RESIZER_WIDTH: f32 = 6.;
/// 焦点在拖动条上时，左右方向键每次调宽的步长（与 Web 助手面板一致）。
const SIDE_PANEL_KEYBOARD_STEP: f32 = 16.;

/// 面板宽度夹在可拖动范围内，且不把主区挤到最小宽度以下（窗口过窄时让面板退到最小宽度）。
fn clamp_side_panel_width(width: Pixels, viewport: Pixels) -> Pixels {
    let max = SIDE_PANEL_MAX_WIDTH
        .min(viewport - SIDE_PANEL_MAIN_MIN_WIDTH)
        .max(SIDE_PANEL_MIN_WIDTH);
    width.clamp(SIDE_PANEL_MIN_WIDTH, max)
}

/// 方向键调宽：向左变宽、向右变窄；其他键或夹取后宽度不变返回 `None`。
fn keyboard_resized_width(width: Pixels, key: &str, viewport: Pixels) -> Option<Pixels> {
    let delta = match key {
        "left" => SIDE_PANEL_KEYBOARD_STEP,
        "right" => -SIDE_PANEL_KEYBOARD_STEP,
        _ => return None,
    };
    let current = clamp_side_panel_width(width, viewport);
    let next = clamp_side_panel_width(current + px(delta), viewport);
    (next != current).then_some(next)
}

/// 面板左缘拖动调宽的拖拽载荷。
struct SidePanelResize;

/// 窗口右侧的全高面板（如 AI 助手），由宿主装配后经 [`ShellView::with_side_panel`] 注入。
///
/// 面板顶栏与主区顶栏同高同底，shell 在宿主插槽右侧追加「收起」按钮；面板占据窗口右上角，
/// 因此 Windows / Linux 的窗口按钮在面板打开时画在面板顶栏，主区顶栏不再画。
pub struct ShellSidePanel {
    /// 面板顶栏插槽（标题与面板自己的按钮）。插槽内可交互元素须自行拦截左键 `mouse_down`
    /// 冒泡，空白处保持窗口拖拽 / 双击。
    header: AnyView,
    content: AnyView,
    /// 「收起」按钮的提示 / 无障碍文案键。
    close_label_key: &'static str,
    /// 面板被打开时调用（经 `cx.defer`，如把焦点交给输入框）。
    on_open: Option<ShellActionHandler>,
    /// 面板被收起时调用（经 `cx.defer`，如归还打开前的焦点）。
    on_close: Option<ShellActionHandler>,
}

impl ShellSidePanel {
    pub fn new(
        header: impl Into<AnyView>,
        content: impl Into<AnyView>,
        close_label_key: &'static str,
    ) -> Self {
        Self {
            header: header.into(),
            content: content.into(),
            close_label_key,
            on_open: None,
            on_close: None,
        }
    }

    /// 面板被打开时的回调（在 `cx.defer` 中执行）。
    #[must_use]
    pub fn on_open(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_open = Some(Rc::new(handler));
        self
    }

    /// 面板被收起时的回调（在 `cx.defer` 中执行）。
    #[must_use]
    pub fn on_close(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(handler));
        self
    }
}

type CloseRequestHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// 使用 FluxDown 自定义标题栏承载任意能力页面的辅助窗口。
pub struct AuxiliaryWindowView {
    _translator: Entity<Translator>,
    title: SharedString,
    /// 已写入 OS 窗口标题的默认标题；与 `title` 不同说明语言切换后需要同步。
    os_title: SharedString,
    /// 宿主设置的动态标题（如任务文件名）；存在时优先于按语言刷新的默认标题。
    title_override: Option<SharedString>,
    content: AnyView,
    close_requested: Option<CloseRequestHandler>,
    /// 窗口是否可由用户调整尺寸；`false` 时 Windows / Linux 自绘只含最小化 + 关闭的标题栏
    /// （系统不会响应最大化，留着只会误导）。macOS 恒用系统交通灯。
    resizable: bool,
    /// 内容视图是否自行按区域着色（[`Pane`]）；`false` 时外壳给内容区铺一层内容面底色。
    content_paints_panes: bool,
    /// 已应用到 macOS 交通灯的纵向偏移；标题栏随文字放大撑高时重新居中。
    traffic_light_y: Pixels,
}

impl AuxiliaryWindowView {
    /// 创建跟随共享语言状态更新标题的辅助窗口 chrome。
    pub fn new(
        translator: Entity<Translator>,
        title_key: &'static str,
        content: AnyView,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = SharedString::from(translator.read(cx).text(title_key).to_owned());
        cx.observe(&translator, move |this, translator, cx| {
            this.title = SharedString::from(translator.read(cx).text(title_key).to_owned());
            cx.notify();
        })
        .detach();
        Self {
            _translator: translator,
            os_title: title.clone(),
            title,
            title_override: None,
            content,
            close_requested: None,
            resizable: true,
            content_paints_panes: false,
            traffic_light_y: crate::initial_traffic_light_y(),
        }
    }

    /// 声明承载窗口是否可调整尺寸（默认可调）；应与窗口选项的 `is_resizable` 保持一致。
    #[must_use]
    pub fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    /// 声明内容视图自行按区域着色（如设置窗口的侧栏 + 内容面）：外壳不再给内容区铺底色，
    /// 半透明模式下避免两层底色叠加。内容视图必须用 `pane(..)` 覆盖自己的全部区域。
    #[must_use]
    pub fn content_paints_panes(mut self) -> Self {
        self.content_paints_panes = true;
        self
    }

    /// 接管用户点 X 的关闭请求；回调负责收尾，程序主动移除窗口不触发它。
    #[must_use]
    pub fn on_close_requested(
        mut self,
        callback: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &App,
    ) -> Self {
        let callback = Rc::new(callback);
        let native_close = callback.clone();
        window.on_window_should_close(cx, move |window, cx| {
            native_close(window, cx);
            false
        });
        self.close_requested = Some(callback);
        self
    }

    /// 以动态文本覆盖标题（传 `None` 恢复按语言键显示的默认标题）。
    pub fn set_title(&mut self, title: Option<SharedString>, cx: &mut Context<Self>) {
        if self.title_override != title {
            if title.is_none() {
                // 宿主自己写过 OS 标题；恢复默认时需要重新同步。
                self.os_title = SharedString::default();
            }
            self.title_override = title;
            cx.notify();
        }
    }

    /// 辅助窗口标题栏：与主窗口统一顶栏同为 chrome 底 + hairline 底线；标题 sm MEDIUM，
    /// 三平台一致左对齐（macOS 紧随交通灯，Windows/Linux 自窗口左缘起）。
    ///
    /// 标题行以绝对定位铺满拖动区、不参与内容宽度：gpui-component 的拖动区不允许收缩，
    /// 在流内的单行标题会按其不换行的最小宽度把右侧窗口控制按钮挤出窗口。
    /// 不可调尺寸的窗口在 Windows / Linux 改用 [`CustomTitleBar::fixed_size`]（无最大化按钮）。
    fn render_title_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let extended = theme.extended().colors;
        let chrome = theme.pane(Pane::Chrome);
        let spacing = tokens.spacing;
        let typography = tokens.typography.clone();
        let height = crate::title_bar_height(cx);
        let title_row = h_flex()
            .absolute()
            .inset_0()
            .items_center()
            .pl(spacing.sm)
            .pr(spacing.md)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(typography.sm.size)
                    .line_height(typography.sm.line_height)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.colors.foreground)
                    .child(
                        self.title_override
                            .clone()
                            .unwrap_or_else(|| self.title.clone()),
                    ),
            );

        // 显式 `.bg` 覆盖 gpui-component 默认渐变；`.h` 经 refine_style 覆盖默认 34px。
        if !self.resizable && !cfg!(target_os = "macos") {
            return CustomTitleBar::fixed_size()
                .pl(spacing.sm)
                .h(height)
                .bg(chrome)
                .border_color(extended.hairline)
                .child(title_row)
                .into_any_element();
        }
        let mut title_bar = TitleBar::new();
        if let Some(callback) = self.close_requested.clone() {
            title_bar = title_bar.on_close_window(move |_, window, cx| callback(window, cx));
        }
        #[cfg(not(target_os = "macos"))]
        let title_bar = title_bar.pl(spacing.sm);
        title_bar
            .h(height)
            .bg(chrome)
            .border_color(extended.hairline)
            .child(title_row)
            .into_any_element()
    }
}

impl Render for AuxiliaryWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::sync_traffic_light(
            window,
            crate::title_bar_height(cx),
            &mut self.traffic_light_y,
        );
        // 构造时拿不到 Window：语言切换后在渲染期把默认标题同步到 OS 窗口标题。
        if self.title_override.is_none() && self.os_title != self.title {
            window.set_window_title(&self.title);
            self.os_title = self.title.clone();
        }
        let theme = active_theme(cx);
        let colors = theme.tokens().colors;
        // 窗口底只在不透明时铺色；半透明时标题栏与内容区各自着色一次。
        let content_fill = if self.content_paints_panes {
            gpui::transparent_black()
        } else {
            theme.pane(Pane::Surface)
        };
        v_flex()
            .size_full()
            .relative()
            .bg(theme.nested_pane(Pane::Surface))
            .text_color(colors.foreground)
            .child(self.render_title_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .bg(content_fill)
                    .child(self.content.clone()),
            )
    }
}

/// GPUI 窗口外壳：窗口 chrome（顶栏 / 活动栏 / 状态栏）、路由与内容槽位；
/// chrome 条目的摆放由 [`ChromeLayout`] 决定（渲染见 `chrome.rs`）。
pub struct ShellView {
    pub(crate) translator: Entity<Translator>,
    pub(crate) active_route: Option<RouteId>,
    pub(crate) routes: Vec<ShellRoute>,
    pub(crate) actions: Vec<ShellAction>,
    pub(crate) widgets: Vec<ShellWidget>,
    pub(crate) catalog: Vec<ChromeItemSpec>,
    pub(crate) layout: ChromeLayout,
    pub(crate) on_layout_change: LayoutChangeHandler,
    pub(crate) on_entry_visibility_change: Option<EntryVisibilityHandler>,
    /// 布局编辑模式：条目可拖放，自身交互暂停。
    pub(crate) editing: bool,
    /// 已应用到 macOS 交通灯的纵向偏移；标题栏随文字放大撑高时重新居中。
    traffic_light_y: Pixels,
    /// 首帧渲染时记下的窗口句柄，用于 `on_activate` 回调。
    window: Option<AnyWindowHandle>,
    /// 宿主最近一次下发（或本窗口写回）的布局偏好；动态路由变化时据此重新归一化。
    pub(crate) stored_layout: Option<Value>,
    /// Windows / Linux 标题栏内的应用菜单；`None` = 不显示（宿主按偏好注入，macOS 恒为 `None`）。
    menu_bar: Option<Entity<AppMenuBar>>,
    /// 右侧全高面板；`None` = 本窗口没有面板。
    side_panel: Option<ShellSidePanel>,
    side_panel_open: bool,
    /// 用户拖出的面板宽度（渲染时再按窗口宽度夹取）。
    side_panel_width: Pixels,
    /// 面板左缘拖动条的焦点（Tab 可达；聚焦时方向键调宽）。
    side_panel_resizer_focus: FocusHandle,
    entrance: Entrance,
}

impl ShellView {
    /// 创建 shell，并使用传入顺序的首条路由作为初始页面；布局先取目录默认值，
    /// 宿主随后经 [`Self::apply_layout`] 应用偏好。
    pub fn new(
        translator: Entity<Translator>,
        routes: Vec<ShellRoute>,
        actions: Vec<ShellAction>,
        chrome: ShellChrome,
        cx: &mut Context<Self>,
    ) -> Self {
        let active_route = routes.first().map(|route| route.id.clone());
        cx.observe(&translator, |_, _, cx| cx.notify()).detach();
        // 标题栏 logo 可在运行期更换（应用图标设置）；retained 渲染必须显式通知。
        cx.observe_global::<crate::assets::AppLogo>(|_, cx| cx.notify())
            .detach();
        for route in &routes {
            Self::observe_sidebar(route, cx);
        }
        let ShellChrome {
            widgets,
            catalog,
            on_layout_change,
        } = chrome;
        Self {
            translator,
            active_route,
            routes,
            actions,
            widgets,
            layout: ChromeLayout::default_for(&catalog),
            catalog,
            on_layout_change,
            on_entry_visibility_change: None,
            editing: false,
            traffic_light_y: crate::initial_traffic_light_y(),
            window: None,
            stored_layout: None,
            menu_bar: None,
            side_panel: None,
            side_panel_open: false,
            side_panel_width: SIDE_PANEL_WIDTH,
            side_panel_resizer_focus: cx.focus_handle().tab_stop(true),
            entrance: Entrance::default(),
        }
    }

    /// 各区域自窗口四周依次弹到位；减弱动态效果时直接显示。
    pub fn play_entrance(&mut self, cx: &mut Context<Self>) {
        if !cx.reduce_motion() {
            self.entrance.play(cx.background_executor().now());
            cx.notify();
        }
    }

    /// 最近一次布局后各区域的外框（窗口坐标）：顶栏、活动栏、状态栏、侧栏与内容；未显示的不含。
    pub fn region_bounds(&self, cx: &App) -> Vec<Bounds<Pixels>> {
        let chrome = [Region::TitleBar, Region::Rail, Region::StatusBar]
            .into_iter()
            .filter_map(|region| self.entrance.bounds(region));
        let sidebar = self
            .active_route
            .as_ref()
            .and_then(|active| self.routes.iter().find(|route| route.id == *active))
            .and_then(|route| route.sidebar.as_ref())
            .map(|sidebar| sidebar.read(cx))
            .filter(|sidebar| sidebar.is_available() && !sidebar.is_collapsed())
            .map(SidebarState::width);
        let content = self
            .entrance
            .bounds(Region::Content)
            .into_iter()
            .flat_map(|content| match sidebar {
                Some(width) if width < content.size.width => vec![
                    Bounds::new(content.origin, size(width, content.size.height)),
                    Bounds::new(
                        point(content.origin.x + width, content.origin.y),
                        size(content.size.width - width, content.size.height),
                    ),
                ],
                _ => vec![content],
            });
        chrome.chain(content).collect()
    }

    /// 注入右侧面板（默认收起）。
    #[must_use]
    pub fn with_side_panel(mut self, panel: ShellSidePanel) -> Self {
        self.side_panel = Some(panel);
        self
    }

    /// 注册宿主托管条目在自定义布局里切换显隐时的回调（入参为 `(布局条目 id, 是否显示, cx)`）。
    #[must_use]
    pub fn on_entry_visibility_change(
        mut self,
        handler: impl Fn(&str, bool, &mut App) + 'static,
    ) -> Self {
        self.on_entry_visibility_change = Some(Rc::new(handler));
        self
    }

    /// 右侧面板是否打开。
    pub fn is_side_panel_open(&self) -> bool {
        self.side_panel_open && self.side_panel.is_some()
    }

    /// 打开 / 收起右侧面板；打开时调用面板的 `on_open`，收起时调用 `on_close`。没有面板时忽略。
    pub fn set_side_panel_open(&mut self, open: bool, cx: &mut Context<Self>) {
        let Some(panel) = &self.side_panel else {
            return;
        };
        if self.side_panel_open == open {
            return;
        }
        self.side_panel_open = open;
        let handler = if open {
            panel.on_open.clone()
        } else {
            panel.on_close.clone()
        };
        if let Some(handler) = handler {
            self.run_in_window(handler, cx);
        }
        cx.notify();
    }

    /// 切换右侧面板。
    pub fn toggle_side_panel(&mut self, cx: &mut Context<Self>) {
        self.set_side_panel_open(!self.side_panel_open, cx);
    }

    /// 切换到指定路由（宿主导航入口）；不可见或不存在的路由忽略。
    pub fn navigate(&mut self, route: RouteId, cx: &mut Context<Self>) {
        if self.active_route.as_ref() == Some(&route)
            || !self.routes.iter().any(|r| r.is_visible() && r.id == route)
        {
            return;
        }
        self.active_route = Some(route.clone());
        self.activate(&route, cx);
        cx.notify();
    }

    /// 当前激活的路由。
    pub fn active_route(&self) -> Option<&RouteId> {
        self.active_route.as_ref()
    }

    /// 路由被激活：经 `cx.defer` 调用其 `on_activate`（避免重入 shell）；窗口句柄在首帧渲染时补记。
    fn activate(&self, route: &RouteId, cx: &mut Context<Self>) {
        let Some(handler) = self
            .routes
            .iter()
            .find(|r| &r.id == route)
            .and_then(|r| r.on_activate.clone())
        else {
            return;
        };
        self.run_in_window(handler, cx);
    }

    /// 经 `cx.defer` 在本窗口内执行宿主回调（避免重入 shell）；首帧渲染前窗口句柄未知，跳过。
    fn run_in_window(&self, handler: ShellActionHandler, cx: &mut Context<Self>) {
        let Some(window) = self.window else {
            return;
        };
        cx.defer(move |cx| {
            let Ok(()) = window.update(cx, |_, window, cx| handler(window, cx)) else {
                // 窗口已关闭，无需执行。
                return;
            };
        });
    }

    fn observe_sidebar(route: &ShellRoute, cx: &mut Context<Self>) {
        if let Some(sidebar) = &route.sidebar {
            let route_id = route.id.clone();
            cx.observe(sidebar, move |this, _, cx| {
                if this.active_route.as_ref() == Some(&route_id) {
                    cx.notify();
                }
            })
            .detach();
        }
    }

    /// 替换全部 `plugin:` 前缀的动态路由（以及活动栏目录里对应条目）；位置由已存布局偏好重新归一化，
    /// 因此晚到或重装的插件能找回原位置。本方法从不写回偏好。
    pub fn set_dynamic_routes(&mut self, mut routes: Vec<ShellRoute>, cx: &mut Context<Self>) {
        let mut seen = HashSet::new();
        routes.retain(|route| route.id.is_dynamic() && seen.insert(route.id.clone()));
        for route in &routes {
            Self::observe_sidebar(route, cx);
        }
        self.routes.retain(|route| !route.id.is_dynamic());
        self.routes.extend(routes);
        self.catalog
            .retain(|spec| !spec.id.starts_with(DYNAMIC_ROUTE_PREFIX));
        self.catalog
            .extend(self.routes.iter().filter(|r| r.id.is_dynamic()).map(|r| {
                ChromeItemSpec::new(
                    r.id.0.clone(),
                    ChromeZone::RailTop,
                    ChromeFamilies::RAIL_TITLE,
                )
            }));
        self.layout = ChromeLayout::from_value(self.stored_layout.as_ref(), &self.catalog);
        let active_exists = self
            .active_route
            .as_ref()
            .is_some_and(|active| self.routes.iter().any(|r| &r.id == active));
        if !active_exists {
            let next = self
                .routes
                .iter()
                .find(|r| r.is_visible())
                .or(self.routes.first())
                .map(|r| r.id.clone());
            self.active_route = next.clone();
            if let Some(next) = next {
                self.activate(&next, cx);
            }
        }
        cx.notify();
    }

    /// 按活动栏按钮 id 设置宿主托管路由或动作的可见性（偏好 / 能力回流入口）；
    /// 隐藏当前活跃路由时自动切到首条可见路由。
    pub fn set_entry_visibility(
        &mut self,
        button_id: &str,
        visibility: EntryVisibility,
        cx: &mut Context<Self>,
    ) {
        if let Some(route) = self.routes.iter_mut().find(|r| &*r.button_id == button_id) {
            if route.host_visibility == Some(visibility) {
                return;
            }
            route.host_visibility = Some(visibility);
            let id = route.id.clone();
            if !route.is_visible() && self.active_route.as_ref() == Some(&id) {
                self.active_route = self
                    .routes
                    .iter()
                    .find(|r| r.is_visible())
                    .map(|r| r.id.clone());
            }
            cx.notify();
            return;
        }
        let Some(action) = self.actions.iter_mut().find(|a| a.button_id == button_id) else {
            return;
        };
        if action.host_visibility == Some(visibility) {
            return;
        }
        action.host_visibility = Some(visibility);
        cx.notify();
    }

    /// 设置标题栏应用菜单栏（宿主偏好回流入口）；`None` 隐藏。
    pub fn set_menu_bar(&mut self, menu_bar: Option<Entity<AppMenuBar>>, cx: &mut Context<Self>) {
        if self.menu_bar.as_ref().map(Entity::entity_id) == menu_bar.as_ref().map(Entity::entity_id)
        {
            return;
        }
        self.menu_bar = menu_bar;
        cx.notify();
    }

    /// 统一顶栏：macOS 交通灯 / Windows·Linux logo + 应用菜单，其后是顶栏左区、当前活跃路由的
    /// 插槽与顶栏右区。Windows·Linux 的窗口按钮由 `TitleBar` 自带；右侧面板打开时窗口按钮随
    /// 窗口右上角移到面板顶栏，主区顶栏改用不画按钮的 [`CustomTitleBar::without_controls`]。
    fn render_title_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let spacing = theme.tokens().spacing;
        let extended = theme.extended().colors;
        let chrome = theme.pane(Pane::Chrome);
        let is_macos = cfg!(target_os = "macos");
        // macOS 交通灯占据左侧，不渲染 logo；应用菜单走原生菜单栏。
        let leading = (!is_macos).then(|| {
            h_flex()
                .h_full()
                .flex_none()
                .items_center()
                .gap(spacing.sm)
                .child(img(app_logo_source(cx)).size(px(16.)))
                .children(self.menu_bar.clone().map(|menu_bar| {
                    h_flex()
                        .h_full()
                        .items_center()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(menu_bar)
                }))
        });
        let slot = self.active_title_bar();
        let title_leading = self.render_title_zone(ChromeZone::TitleLeading, window, cx);
        let title_trailing = self.render_title_zone(ChromeZone::TitleTrailing, window, cx);
        let sidebar_toggle = self
            .active_route
            .as_ref()
            .and_then(|id| self.routes.iter().find(|route| route.id == *id))
            .and_then(|route| route.sidebar.as_ref())
            .filter(|sidebar| sidebar.read(cx).is_available())
            .map(|sidebar| self.render_sidebar_toggle(sidebar, cx));
        // 绝对定位铺满拖动区：标题行不参与 gpui-component 拖动区的内容宽度，窗口控制按钮不会被挤出。
        let row = h_flex()
            .absolute()
            .inset_0()
            .items_center()
            .gap(spacing.sm)
            .pr(if is_macos { spacing.md } else { spacing.sm })
            .children(leading)
            .children(sidebar_toggle)
            .children(slot)
            .children(title_leading)
            .child(div().flex_1().min_w_0())
            .children(title_trailing);
        let height = crate::title_bar_height(cx);

        // 显式 `.bg` 覆盖 gpui-component 默认渐变；`.h` 经 refine_style 覆盖默认 34px。
        if !is_macos && self.is_side_panel_open() {
            return CustomTitleBar::without_controls()
                .pl(spacing.sm)
                .h(height)
                .bg(chrome)
                .border_color(extended.hairline)
                .child(row)
                .into_any_element();
        }
        let title_bar = TitleBar::new();
        #[cfg(not(target_os = "macos"))]
        let title_bar = title_bar.pl(spacing.sm);
        title_bar
            .h(height)
            .bg(chrome)
            .border_color(extended.hairline)
            .child(row)
            .into_any_element()
    }

    /// 右侧全高面板：顶栏（宿主插槽 + 收起按钮；Windows·Linux 另有窗口按钮）+ 内容，左缘可拖动调宽。
    fn render_side_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.side_panel.as_ref().filter(|_| self.side_panel_open)?;
        let theme = active_theme(cx);
        let spacing = theme.tokens().spacing;
        let extended = theme.extended();
        let label = SharedString::from(
            self.translator
                .read(cx)
                .text(panel.close_label_key)
                .to_owned(),
        );
        let tooltip = label.clone();
        let close = div()
            .id("shell-side-panel-close-tooltip")
            .flex_none()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
            .child(
                toolbar_action_button(
                    "shell-side-panel-close",
                    label,
                    Icon::new(FluxIcon::PanelRight).size(extended.icon.md),
                    false,
                    false,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.set_side_panel_open(false, cx))),
            );
        let row = h_flex()
            .absolute()
            .inset_0()
            .items_center()
            .gap(spacing.xs)
            .pl(spacing.md)
            .pr(spacing.sm)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(panel.header.clone()),
            )
            .child(close);
        // 左上角不是窗口圆角，清掉 `TitleBar` 自带的圆角；macOS 交通灯不在这里，去掉默认左内边距。
        let title_bar = TitleBar::new()
            .pl(px(0.))
            .rounded_tl(px(0.))
            .h(crate::title_bar_height(cx))
            .bg(theme.pane(Pane::Chrome))
            .border_color(extended.colors.hairline)
            .child(row);
        let width = clamp_side_panel_width(self.side_panel_width, window.viewport_size().width);
        Some(
            v_flex()
                .id("shell-side-panel")
                .relative()
                .h_full()
                .w(width)
                .flex_none()
                .border_l(extended.stroke.thin)
                .border_color(extended.colors.hairline)
                .child(title_bar)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        // 面板内容不自绘底色；透明模式下窗口底不画，由这里着一次窗口底色。
                        .bg(theme.pane(Pane::Background))
                        .child(panel.content.clone()),
                )
                .child(self.render_side_panel_resizer(cx))
                .into_any_element(),
        )
    }

    /// 面板左缘的拖动调宽命中区（骑在分界线上，盖住两侧各一半）；可聚焦，方向键调宽。
    fn render_side_panel_resizer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ring = active_theme(cx).tokens().colors.ring;
        div()
            .id("shell-side-panel-resizer")
            .track_focus(&self.side_panel_resizer_focus)
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(-SIDE_PANEL_RESIZER_WIDTH / 2.))
            .w(px(SIDE_PANEL_RESIZER_WIDTH))
            .occlude()
            .cursor_col_resize()
            .focus_visible(move |style| style.bg(ring.opacity(0.6)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.side_panel_resizer_focus, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let viewport = window.viewport_size().width;
                if let Some(width) =
                    keyboard_resized_width(this.side_panel_width, &event.keystroke.key, viewport)
                {
                    this.side_panel_width = width;
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .on_drag(SidePanelResize, |_, _, _, cx| cx.new(|_| Empty))
            .on_drag_move(cx.listener(
                |this, event: &DragMoveEvent<SidePanelResize>, window, cx| {
                    let viewport = window.viewport_size().width;
                    let width = clamp_side_panel_width(viewport - event.event.position.x, viewport);
                    if this.side_panel_width != width {
                        this.side_panel_width = width;
                        cx.notify();
                    }
                },
            ))
    }

    fn render_sidebar_toggle(
        &self,
        sidebar: &Entity<SidebarState>,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let key = if sidebar.read(cx).is_collapsed() {
            "expandSidebar"
        } else {
            "collapseSidebar"
        };
        let label = SharedString::from(self.translator.read(cx).text(key).to_owned());
        sidebar_toggle_button("shell-sidebar-toggle", label, sidebar, cx)
    }

    /// 当前活跃路由挂载的顶栏插槽。
    fn active_title_bar(&self) -> Option<AnyView> {
        self.active_route
            .as_ref()
            .and_then(|active| self.routes.iter().find(|route| route.id == *active))
            .and_then(|route| route.title_bar.clone())
    }

    /// 自绘动作视图的按钮位尺寸（视图按此尺寸绘制以与图标按钮对齐）。
    pub const ACTION_BUTTON_SIZE: Pixels = ACTIVITY_BUTTON_SIZE;

    fn active_content(&self) -> AnyElement {
        self.active_route
            .as_ref()
            .and_then(|active| self.routes.iter().find(|route| route.id == *active))
            .map_or_else(
                || div().into_any_element(),
                |route| route.view.clone().into_any_element(),
            )
    }
}

impl Render for ShellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.window.is_none() {
            self.window = Some(window.window_handle());
            if let Some(route) = self.active_route.clone() {
                self.activate(&route, cx);
            }
        }
        crate::sync_traffic_light(
            window,
            crate::title_bar_height(cx),
            &mut self.traffic_light_y,
        );
        let theme = active_theme(cx);
        let colors = theme.tokens().colors;
        // 透明模式下各区域自带半透明底色，窗口底不再着色（否则与区域底色叠加变实）。
        let frame_fill = theme.nested_pane(Pane::Background);
        let backdrop = backdrop_image(cx).map(|image| {
            img(image)
                .absolute()
                .inset_0()
                .size_full()
                .object_fit(ObjectFit::Cover)
        });
        let title_bar = self.render_title_bar(window, cx);
        let banner = self.render_edit_banner(cx);
        let activity_bar = self.render_activity_bar(window, cx);
        let status_bar = self.render_status_bar(window, cx);
        let side_panel = self.render_side_panel(window, cx);
        let content = self.active_content();
        let entrance = self.entrance.frame(cx.background_executor().now());
        if entrance.is_moving() {
            window.request_animation_frame();
        }
        let title_bar = entrance
            .region(Region::TitleBar)
            .w_full()
            .flex_none()
            .child(title_bar);
        let rail = entrance.region(Region::Rail).h_full().flex_none();
        let activity_bar = activity_bar.map(|activity_bar| rail.child(activity_bar));
        let footer = entrance.region(Region::StatusBar).w_full().flex_none();
        let status_bar = status_bar.map(|status_bar| footer.child(status_bar));
        let content = entrance
            .region(Region::Content)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(content);
        let main = v_flex()
            .h_full()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(title_bar)
            .children(banner)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .children(activity_bar)
                    .child(
                        v_flex()
                            .h_full()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(content)
                            .children(status_bar),
                    ),
            );
        let frame = h_flex()
            .size_full()
            .relative()
            .bg(frame_fill)
            .text_color(colors.foreground)
            .children(backdrop);
        // Windows 的自绘标题栏占用原生非客户区的上边线；其余三边仍由系统绘制。
        let frame =
            if cfg!(target_os = "windows") && !window.is_maximized() && !window.is_fullscreen() {
                frame
                    .border_t(px(1. / window.scale_factor()))
                    .border_color(colors.border)
            } else {
                frame
            };
        frame
            .on_key_down(cx.listener(Self::on_edit_key_down))
            .child(main)
            .children(side_panel)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc, time::Duration};

    use fluxdown_ui_components::FluxIcon;
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{Empty, TestApp};
    use serde_json::json;

    use super::*;

    #[test]
    fn keyboard_resize_steps_and_clamps() {
        let viewport = px(1600.);
        assert_eq!(
            keyboard_resized_width(px(400.), "left", viewport),
            Some(px(416.))
        );
        assert_eq!(
            keyboard_resized_width(px(400.), "right", viewport),
            Some(px(384.))
        );
        assert_eq!(keyboard_resized_width(px(400.), "up", viewport), None);
        // 到顶 / 到底不再变化。
        assert_eq!(
            keyboard_resized_width(SIDE_PANEL_MAX_WIDTH, "left", viewport),
            None
        );
        assert_eq!(
            keyboard_resized_width(SIDE_PANEL_MIN_WIDTH, "right", viewport),
            None
        );
        // 窗口过窄时主区至少留 360：上限随视口收窄（900 - 360 = 540）。
        assert_eq!(
            keyboard_resized_width(px(500.), "left", px(900.)),
            Some(px(516.))
        );
        assert_eq!(keyboard_resized_width(px(540.), "left", px(900.)), None);
    }

    struct Host {
        shell: Entity<ShellView>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Empty
        }
    }

    fn view(cx: &mut App) -> AnyView {
        cx.new(|_| Empty).into()
    }

    fn route(cx: &mut App, id: &'static str) -> ShellRoute {
        ShellRoute::plugin(
            RouteId::new(id),
            SharedString::new_static(id),
            Icon::new(FluxIcon::Sparkles),
            view(cx),
        )
    }

    fn route_ids(shell: &ShellView) -> Vec<String> {
        shell
            .routes
            .iter()
            .map(|r| r.id.as_str().to_owned())
            .collect()
    }

    fn open(app: &mut TestApp) -> gpui::TestAppWindow<Host> {
        app.open_window(|window, cx| {
            let catalog = I18nCatalog::load_embedded().expect("embedded translations");
            let translator = cx.new(|_| catalog.translator("en"));
            let downloads = ShellRoute::new(
                RouteId::new("downloads"),
                "activity-downloads",
                "activity-downloads-tooltip",
                "downloads",
                Icon::new(FluxIcon::Sparkles),
                view(cx),
            );
            let chrome = ShellChrome {
                widgets: Vec::new(),
                catalog: vec![ChromeItemSpec::new(
                    "downloads",
                    ChromeZone::RailTop,
                    ChromeFamilies::ALL,
                )],
                on_layout_change: Rc::new(|_, _| {}),
            };
            let shell =
                cx.new(|cx| ShellView::new(translator, vec![downloads], Vec::new(), chrome, cx));
            let handle = window.window_handle();
            shell.update(cx, |shell, _| shell.window = Some(handle));
            Host { shell }
        })
    }

    /// 以 shell 为窗口内容，供需要真实布局的测试使用。
    struct Framed(Entity<ShellView>);

    impl Render for Framed {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    #[test]
    fn regions_follow_the_layout_and_settle_after_the_entrance() {
        let mut app = TestApp::new();
        app.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
        });
        let mut win = app.open_window(|_, cx| {
            let catalog = I18nCatalog::load_embedded().expect("embedded translations");
            let translator = cx.new(|_| catalog.translator("en"));
            let sidebar = cx.new(|cx| SidebarState::new(px(200.), px(100.)..px(400.), cx));
            let routes = vec![
                route(cx, "plugin:a:one").with_sidebar(sidebar),
                route(cx, "plugin:a:two"),
            ];
            let spec = |id, zone| ChromeItemSpec::new(id, zone, ChromeFamilies::ALL);
            let chrome = ShellChrome {
                widgets: vec![ShellWidget::new("status", "downloads", |_, _, _| {
                    Some(div().size(px(8.)).into_any_element())
                })],
                catalog: vec![
                    spec("plugin:a:one", ChromeZone::RailTop),
                    spec("plugin:a:two", ChromeZone::RailTop),
                    spec("status", ChromeZone::StatusLeading),
                ],
                on_layout_change: Rc::new(|_, _| {}),
            };
            Framed(cx.new(|cx| ShellView::new(translator, routes, Vec::new(), chrome, cx)))
        });
        win.draw();
        let view = win.update(|_, window, _| window.viewport_size());
        let regions = |win: &gpui::TestAppWindow<Framed>| {
            win.read(|host, cx| host.0.read(cx).region_bounds(cx))
        };
        let settled = regions(&win);
        let [title, rail, status, sidebar, content] = settled[..] else {
            panic!("unexpected regions: {settled:?}");
        };
        assert_eq!((title.top(), title.size.width), (px(0.), view.width));
        assert_eq!((rail.top(), rail.bottom()), (title.bottom(), view.height));
        assert_eq!(
            (sidebar.left(), sidebar.size.width),
            (rail.right(), px(200.))
        );
        assert_eq!(
            (content.left(), content.right()),
            (sidebar.right(), view.width)
        );
        assert_eq!(
            (status.top(), status.bottom()),
            (content.bottom(), view.height)
        );

        win.update(|host, _, cx| host.0.update(cx, |shell, cx| shell.play_entrance(cx)));
        win.draw();
        assert_ne!(regions(&win), settled);
        app.advance_clock(Duration::from_secs(2));
        win.update(|host, _, cx| host.0.update(cx, |_, cx| cx.notify()));
        win.draw();
        assert_eq!(regions(&win), settled);
    }

    #[test]
    fn dynamic_routes_follow_plugin_entries() {
        let mut app = TestApp::new();
        let mut win = open(&mut app);
        let activated = Rc::new(Cell::new(0_u32));

        win.update(|host, _, cx| {
            host.shell.update(cx, |shell, cx| {
                let counter = Rc::clone(&activated);
                let one = route(cx, "plugin:a:one")
                    .on_activate(Rc::new(move |_, _| counter.set(counter.get() + 1)));
                let two = route(cx, "plugin:a:two");
                // 非 `plugin:` 前缀的路由必须被丢弃。
                let foreign = route(cx, "foreign");
                shell.set_dynamic_routes(vec![one, two, foreign], cx);
                assert_eq!(
                    route_ids(shell),
                    ["downloads", "plugin:a:one", "plugin:a:two"]
                );
                assert!(shell.catalog.iter().any(|s| s.id == "plugin:a:one"));
                assert!(shell.layout.zone_of("plugin:a:two").is_some());
                shell.navigate(RouteId::new("plugin:a:one"), cx);
                assert_eq!(shell.active_route, Some(RouteId::new("plugin:a:one")));
                // 不存在的路由被忽略。
                shell.navigate(RouteId::new("plugin:zzz"), cx);
                assert_eq!(shell.active_route, Some(RouteId::new("plugin:a:one")));
            });
        });
        assert_eq!(activated.get(), 1);

        win.update(|host, _, cx| {
            host.shell.update(cx, |shell, cx| {
                let two = route(cx, "plugin:a:two");
                shell.set_dynamic_routes(vec![two], cx);
                assert_eq!(route_ids(shell), ["downloads", "plugin:a:two"]);
                assert_eq!(shell.active_route, Some(RouteId::new("downloads")));
                assert!(!shell.catalog.iter().any(|s| s.id == "plugin:a:one"));
                assert_eq!(shell.layout.zone_of("plugin:a:one"), None);

                shell.set_dynamic_routes(Vec::new(), cx);
                assert_eq!(route_ids(shell), ["downloads"]);
                assert_eq!(shell.catalog.len(), 1);
            });
        });
        assert_eq!(activated.get(), 1);
    }

    #[test]
    fn hidden_route_drops_active_page_and_blocks_navigation() {
        let mut app = TestApp::new();
        let mut win = open(&mut app);
        win.update(|host, _, cx| {
            host.shell.update(cx, |shell, cx| {
                let id = RouteId::new("plugin:a:one");
                let button_id = "activity-plugin:a:one";
                let fallback = RouteId::new("downloads");
                let optional = route(cx, "plugin:a:one");
                shell.set_dynamic_routes(vec![optional], cx);
                shell.navigate(id.clone(), cx);
                assert_eq!(shell.active_route(), Some(&id));

                shell.set_entry_visibility(button_id, EntryVisibility::Hidden, cx);
                assert_eq!(shell.active_route(), Some(&fallback));
                shell.navigate(id.clone(), cx);
                assert_eq!(shell.active_route(), Some(&fallback));

                shell.set_entry_visibility(button_id, EntryVisibility::Visible, cx);
                assert_eq!(shell.active_route(), Some(&fallback));
                shell.navigate(id.clone(), cx);
                assert_eq!(shell.active_route(), Some(&id));
            });
        });
    }

    #[test]
    fn stored_preference_restores_position_after_reinstall() {
        let mut app = TestApp::new();
        let mut win = open(&mut app);
        win.update(|host, _, cx| {
            host.shell.update(cx, |shell, cx| {
                shell.apply_layout(Some(&json!({"railBottom": ["plugin:a:one"]})), cx);
                assert_eq!(shell.layout.zone_of("plugin:a:one"), None);
                let one = route(cx, "plugin:a:one");
                shell.set_dynamic_routes(vec![one], cx);
                assert_eq!(
                    shell.layout.zone_of("plugin:a:one"),
                    Some(ChromeZone::RailBottom)
                );
            });
        });
    }
}
