//! 设置页的自有布局原语：文字、按钮、控件；页面结构见 [`page`]。
//!
//! 视觉规则与全客户端一致（见 `fluxdown_ui_components::kit`）：
//! - 分组卡片 = surface + hairline 描边 + `radius.lg`，行间 hairline 分隔，不加阴影；
//! - 组标题 [`group_heading`]（sm SEMIBOLD 正文色），分组间距 `spacing.xl`；行标题 `typography.sm`，
//!   说明 `typography.xs` 二级文字色；内容区单列、最大宽度 [`CONTENT_MAX_WIDTH`]（[`SettingsTab::wide`] 豁免）；
//! - 说明只写一句短句并完整显示，不截断；更长的解释用 [`SettingsRow::help`] 收进标题旁图标；
//! - 右侧控件一律统一档 [`fluxdown_ui_theme::CONTROL_HEIGHT`]（28）：按钮 / 输入走 `ControlExt::control`，
//!   下拉为 outline + caret，数字输入同高；横排行最小行高 = `density.control` + [`ROW_MIN_PADDING`]；
//!   开关保持 `Switch`。数字带物理量时必须显示单位（[`Control::unit`] 固定单位，或数字 + 单位下拉）；
//! - 数字、输入、下拉、数字加单位都是同一宽度 [`CONTROL_WIDTH`]，单位放在这个宽度之内（[`beside_unit`]），
//!   左右边缘因此各成一条线；要更宽只能整组改（[`SettingsSection::width`]）；
//! - 列表行内操作（上移 / 下移 / 测试 / 删除…）同高：[`row_button`] / [`row_icon_button`] 只额外禁止被长文本挤压。

mod page;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, FluxIcon, StateLayer, color_transition, dialog_scroll_body,
    dialog_title, dropdown_trigger, level_transition, segmented_tabs, tooltip_view,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Div, ElementId, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Disableable as _, Icon, WindowExt as _,
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState, NumberInput, NumberInputEvent, StepAction},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};
use page::{FieldRenderer, Renderer};
pub(crate) use page::{Flash, NavGroup, SettingsPage, SettingsRow, SettingsSection, SettingsTab};

/// 设置行控件的统一宽度（100% 基准值，随字号缩放）。
pub(crate) const CONTROL_WIDTH: f32 = 208.;
/// 路径、命令、网址等长输入所在分组的控件宽度。
pub(crate) const WIDE_CONTROL_WIDTH: f32 = 320.;
/// 数字旁单位下拉（KB/s、MB/s…）的宽度，含在控件统一宽度之内。
pub(crate) const UNIT_DROPDOWN_WIDTH: f32 = 78.;
/// 横排设置行最小行高 = 控件高（`density.control`）+ 上下各 10px 的留白。
pub(crate) const ROW_MIN_PADDING: f32 = 20.;

/// 「自动 / 自定义」等模式下拉在数字框展开后的宽度。
const MODE_DROPDOWN_WIDTH: f32 = 92.;

/// 「模式下拉 + 自定义数字」合成的统一宽度字段。`level` 0 = 只有下拉，1 = 数字框完全展开，
/// 中间值用于过渡；`dropdown` 与 `number` 都须占满父容器。
pub(crate) fn mode_field(
    width: Option<Pixels>,
    level: f32,
    dropdown: AnyElement,
    number: Option<AnyElement>,
    cx: &App,
) -> Div {
    let theme = active_theme(cx);
    let total = width.unwrap_or_else(|| theme.text_extent(CONTROL_WIDTH));
    let gap = theme.tokens().spacing.xs;
    let number_width = total - theme.text_extent(MODE_DROPDOWN_WIDTH) - gap;
    let shift = (number_width + gap) * level;
    h_flex()
        .w(total)
        .children(number.map(|number| {
            div()
                .flex_none()
                .w(shift)
                .overflow_hidden()
                .child(div().w(number_width).child(number))
        }))
        .child(div().flex_none().w(total - shift).child(dropdown))
}

/// 可选卡片（主题、图标包、应用图标）的外框：描边随选中过渡，悬停 / 按下底色淡入淡出。
pub(crate) fn choice_card(
    id: SharedString,
    selected: bool,
    disabled: bool,
    width: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Stateful<Div> {
    let theme = active_theme(cx);
    let tokens = theme.tokens().clone();
    let extended = theme.extended().colors;
    let ring = color_transition(
        SharedString::from(format!("{id}-ring")),
        if selected {
            tokens.colors.primary
        } else {
            tokens.colors.border
        },
        window,
        cx,
    );
    div()
        .id(id)
        .relative()
        .w(width)
        .p(tokens.spacing.sm)
        .rounded(tokens.radius.lg)
        .border_1()
        .border_color(ring)
        .when(!disabled, |this| {
            this.cursor_pointer().child(
                StateLayer::new((tokens.radius.lg - px(1.)).max(px(0.)))
                    .hover(extended.row_hover)
                    .press(extended.nav_selected),
            )
        })
}

/// 可选卡片右下角的选中勾：随选中淡入淡出，始终占位。
pub(crate) fn choice_mark(
    id: &SharedString,
    selected: bool,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let level = level_transition(
        SharedString::from(format!("{id}-mark")),
        if selected { 1. } else { 0. },
        window,
        cx,
    );
    let theme = active_theme(cx);
    div().flex_none().opacity(level).child(
        Icon::new(FluxIcon::Check)
            .size(theme.extended().icon.sm)
            .text_color(theme.tokens().colors.primary),
    )
}

/// 与单位下拉并排的数字框宽度：两者连同间距合计正好是控件统一宽度。
pub(crate) fn beside_unit(width: Option<Pixels>, cx: &App) -> Option<Pixels> {
    let theme = active_theme(cx);
    width.map(|width| width - theme.text_extent(UNIT_DROPDOWN_WIDTH) - theme.tokens().spacing.xs)
}

/// 正文文字（`typography.sm`，正文色）。
pub(crate) fn body_text(cx: &App) -> Div {
    let tokens = active_theme(cx).tokens();
    div()
        .text_size(tokens.typography.sm.size)
        .line_height(tokens.typography.sm.line_height)
        .text_color(tokens.colors.foreground)
}

/// 辅助说明 / 元信息文字（`typography.xs`，二级文字色）。
pub(crate) fn meta_text(cx: &App) -> Div {
    let tokens = active_theme(cx).tokens();
    div()
        .text_size(tokens.typography.xs.size)
        .line_height(tokens.typography.xs.line_height)
        .text_color(tokens.colors.muted_foreground)
}

/// 分区 / 组标题文字（caption MEDIUM，三级文字色）。
pub(crate) fn caption_heading(cx: &App) -> Div {
    let theme = active_theme(cx);
    let extended = theme.extended();
    div()
        .text_size(extended.caption.size)
        .line_height(extended.caption.line_height)
        .font_weight(FontWeight::MEDIUM)
        .text_color(extended.colors.text_tertiary)
}

/// 设置分组标题（`typography.sm` SEMIBOLD，正文色）：比行标题更醒目，分出「组 > 行」层级。
pub(crate) fn group_heading(cx: &App) -> Div {
    body_text(cx).font_weight(FontWeight::SEMIBOLD)
}

/// 页面内容区左右留白（设置页与 Webhook 独立页共用）。
pub(crate) const CONTENT_PADDING_LEFT: f32 = 28.;
pub(crate) const CONTENT_PADDING_RIGHT: f32 = 24.;

/// 页面标题 + 一行描述（`extended.title` + xs 二级文字）。
pub(crate) fn page_heading(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    cx: &App,
) -> Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let title_style = theme.extended().title;
    v_flex()
        .w_full()
        .gap(tokens.spacing.xxs)
        .child(
            div()
                .text_size(title_style.size)
                .line_height(title_style.line_height)
                .font_weight(title_style.weight)
                .text_color(tokens.colors.foreground)
                .child(title.into()),
        )
        .child(meta_text(cx).truncate().child(description.into()))
}

/// 对话框底栏：右对齐，`spacing.sm` 间距；`leading` 放左端（次要破坏性操作）。
pub(crate) fn dialog_footer(
    leading: Option<AnyElement>,
    actions: impl IntoIterator<Item = AnyElement>,
    cx: &App,
) -> Div {
    let tokens = active_theme(cx).tokens();
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(tokens.spacing.sm)
        .children(leading)
        .child(div().flex_1())
        .children(actions)
}

/// 次要破坏性操作按钮（danger-ghost）：透明底 + 破坏色文字，悬停中性灰。
/// 对话框底栏左端的「删除」用它；列表行内用 [`row_danger_button`]。
pub(crate) fn danger_ghost_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> fluxdown_ui_components::Button {
    let destructive = active_theme(cx).tokens().colors.destructive;
    fluxdown_ui_components::button(id, label, ButtonVariant::Ghost, cx).text_color(destructive)
}

/// 列表行内的文字按钮：套件按钮且不被长文本挤压。
/// 返回值已设置悬停，调用方不得再 `.hover()`。
pub(crate) fn row_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
    cx: &App,
) -> fluxdown_ui_components::Button {
    fluxdown_ui_components::button(id, label, variant, cx).flex_shrink_0()
}

/// 列表行内的「删除」：danger-ghost，不被长文本挤压。
pub(crate) fn row_danger_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> fluxdown_ui_components::Button {
    danger_ghost_button(id, label, cx).flex_shrink_0()
}

/// [`row_button`] 的 loading 版本（异步动作进行中显示旋转图标且不可点击）。
pub(crate) fn row_loading_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
    loading: bool,
    cx: &App,
) -> fluxdown_ui_components::Button {
    fluxdown_ui_components::loading_button(id, label, variant, loading, cx).flex_shrink_0()
}

/// [`row_danger_button`] 的 loading 版本。
pub(crate) fn row_loading_danger_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    loading: bool,
    cx: &App,
) -> fluxdown_ui_components::Button {
    let destructive = active_theme(cx).tokens().colors.destructive;
    fluxdown_ui_components::loading_button(id, label, ButtonVariant::Ghost, loading, cx)
        .text_color(destructive)
        .flex_shrink_0()
}

/// 状态小标签：描边 + 同色文字（caption 字号）。`color` 取语义色（成功 / 警示 / 危险 / 中性）。
pub(crate) fn tone_chip(color: gpui::Hsla, label: impl Into<SharedString>, cx: &App) -> Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let extended = theme.extended();
    div()
        .flex_none()
        .max_w_full()
        .truncate()
        .px(tokens.spacing.xs)
        .rounded(tokens.radius.sm)
        .border_1()
        .border_color(color)
        .text_color(color)
        .text_size(extended.caption.size)
        .line_height(extended.caption.line_height)
        .child(label.into())
}

/// 空状态：FluxIcon 32px 三级文字色 + 标题 sm MEDIUM + 说明 xs，居中。
pub(crate) fn empty_state(
    icon: impl Into<Icon>,
    title: SharedString,
    description: SharedString,
    cx: &App,
) -> Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let extended = theme.extended();
    v_flex()
        .w_full()
        .items_center()
        .gap(tokens.spacing.xs)
        .py(tokens.spacing.lg)
        .child(
            Icon::new(icon)
                .size(px(32.))
                .text_color(extended.colors.text_tertiary),
        )
        .child(body_text(cx).font_weight(FontWeight::MEDIUM).child(title))
        .child(meta_text(cx).text_center().child(description))
}

/// 设置内容区的最大宽度（100% 基准值，随字号缩放）：标题与控件不至于在宽窗口里相隔
/// 一整屏。列表 / 表格类 Tab 用 [`SettingsTab::wide`] 豁免。
pub(crate) const CONTENT_MAX_WIDTH: f32 = 760.;

pub(crate) type Getter<T> = Rc<dyn Fn(&App) -> T>;
pub(crate) type Setter<T> = Rc<dyn Fn(T, &mut App)>;
/// 云同步标记的点击回调：参数是「当前是否同步中」。
pub(crate) type SyncToggle = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// 行内云同步标记：`state` 返回 `None` = 不显示（未登录 / 未开启同步），`Some(true)` = 同步中。
/// 点击时把「当前是否同步中」交给 `toggle`（由它决定直接切换，还是先问以哪一份为准）。
#[derive(Clone)]
pub(crate) struct SyncMark {
    pub state: Getter<Option<bool>>,
    pub toggle: SyncToggle,
    pub on_hint: SharedString,
    pub off_hint: SharedString,
}

/// 行点击动作。
pub(crate) type RowAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// 一行设置的右侧控件。
#[derive(Clone)]
pub(crate) enum Control {
    Switch {
        get: Getter<bool>,
        set: Setter<bool>,
    },
    Number {
        min: f64,
        max: f64,
        step: f64,
        get: Getter<f64>,
        set: Setter<f64>,
        text: NumberText,
    },
    Input {
        get: Getter<SharedString>,
        set: Setter<SharedString>,
        secret: bool,
    },
    Dropdown {
        options: Vec<(SharedString, SharedString)>,
        get: Getter<SharedString>,
        set: Setter<SharedString>,
    },
    Custom(Renderer),
    /// 自绘字段（端口 / 令牌输入、字体选择、数字 + 单位下拉…）：渲染时收到所在分组的控件宽度。
    Field(FieldRenderer),
    /// 入口行：右侧显示当前值与箭头，整行可点（进入子页、打开网址或对话框）。
    Link {
        value: SharedString,
        open: RowAction,
    },
    /// 带行内云同步标记的控件：渲染与排版全部委托给 `inner`。
    Synced {
        mark: SyncMark,
        inner: Box<Control>,
    },
}

impl Control {
    pub(crate) fn switch<G, S>(get: G, set: S) -> Self
    where
        G: Fn(&App) -> bool + 'static,
        S: Fn(bool, &mut App) + 'static,
    {
        Self::Switch {
            get: Rc::new(get),
            set: Rc::new(set),
        }
    }

    pub(crate) fn number<G, S>(min: f64, max: f64, step: f64, get: G, set: S) -> Self
    where
        G: Fn(&App) -> f64 + 'static,
        S: Fn(f64, &mut App) + 'static,
    {
        Self::Number {
            min,
            max,
            step,
            get: Rc::new(get),
            set: Rc::new(set),
            text: NumberText::default(),
        }
    }

    /// 给数字控件加固定单位后缀；对非数字控件无效。
    #[must_use]
    pub(crate) fn unit(mut self, label: impl Into<SharedString>) -> Self {
        if let Some(text) = self.number_text_mut() {
            text.unit = Some(label.into());
        }
        self
    }

    /// 数字为 0 时显示的含义（见 [`NumberText::zero`]）；对非数字控件无效。
    #[must_use]
    pub(crate) fn zero(mut self, label: impl Into<SharedString>) -> Self {
        if let Some(text) = self.number_text_mut() {
            text.zero = Some(label.into());
        }
        self
    }

    fn number_text_mut(&mut self) -> Option<&mut NumberText> {
        match self {
            Self::Number { text, .. } => Some(text),
            Self::Synced { inner, .. } => inner.number_text_mut(),
            _ => None,
        }
    }

    /// 整行点击的动作：开关切换、入口行打开；其余控件自己处理点击。
    fn row_action(&self) -> Option<RowAction> {
        match self {
            Self::Switch { get, set } => {
                let (get, set) = (get.clone(), set.clone());
                Some(Rc::new(move |_, cx| {
                    let next = !get(cx);
                    set(next, cx);
                }))
            }
            Self::Link { open, .. } => Some(open.clone()),
            Self::Synced { inner, .. } => inner.row_action(),
            _ => None,
        }
    }

    pub(crate) fn link(
        value: impl Into<SharedString>,
        open: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::Link {
            value: value.into(),
            open: Rc::new(open),
        }
    }

    pub(crate) fn input<G, S>(get: G, set: S) -> Self
    where
        G: Fn(&App) -> SharedString + 'static,
        S: Fn(SharedString, &mut App) + 'static,
    {
        Self::text_input(false, get, set)
    }

    pub(crate) fn text_input<G, S>(secret: bool, get: G, set: S) -> Self
    where
        G: Fn(&App) -> SharedString + 'static,
        S: Fn(SharedString, &mut App) + 'static,
    {
        Self::Input {
            get: Rc::new(get),
            set: Rc::new(set),
            secret,
        }
    }

    pub(crate) fn dropdown<G, S>(options: Vec<(SharedString, SharedString)>, get: G, set: S) -> Self
    where
        G: Fn(&App) -> SharedString + 'static,
        S: Fn(SharedString, &mut App) + 'static,
    {
        Self::Dropdown {
            options,
            get: Rc::new(get),
            set: Rc::new(set),
        }
    }

    /// 2～3 个短选项的分段控件：选中底块滑动切换。
    pub(crate) fn segmented<G, S>(
        options: Vec<(SharedString, SharedString)>,
        get: G,
        set: S,
    ) -> Self
    where
        G: Fn(&App) -> SharedString + 'static,
        S: Fn(SharedString, &mut App) + 'static,
    {
        let set = Rc::new(set);
        Self::custom(move |disabled, key, _, cx| {
            let current = get(cx);
            let selected = options
                .iter()
                .position(|(value, _)| *value == current)
                .unwrap_or(0);
            let labels: Vec<SharedString> =
                options.iter().map(|(_, label)| label.clone()).collect();
            let values: Vec<SharedString> =
                options.iter().map(|(value, _)| value.clone()).collect();
            let set = set.clone();
            segmented_tabs(
                SharedString::from(format!("{key}-segmented")),
                labels,
                selected,
                move |index, _, cx| {
                    if !disabled && let Some(value) = values.get(index) {
                        set(value.clone(), cx);
                    }
                },
                cx,
            )
        })
    }

    /// 自定义控件；闭包收到禁用态与本行的稳定状态键。
    pub(crate) fn custom<F, E>(render: F) -> Self
    where
        E: IntoElement,
        F: Fn(bool, &SharedString, &mut Window, &mut App) -> E + 'static,
    {
        Self::Custom(Rc::new(move |disabled, key, window, cx| {
            render(disabled, key, window, cx).into_any_element()
        }))
    }

    /// 自绘字段：闭包收到所在分组的控件宽度（`None` = 竖排占满）。
    pub(crate) fn field<F, E>(render: F) -> Self
    where
        E: IntoElement,
        F: Fn(bool, &SharedString, Option<Pixels>, &mut Window, &mut App) -> E + 'static,
    {
        Self::Field(Rc::new(move |disabled, key, width, window, cx| {
            render(disabled, key, width, window, cx).into_any_element()
        }))
    }

    /// 给控件挂上行内云同步标记。
    #[must_use]
    pub(crate) fn synced(self, mark: SyncMark) -> Self {
        Self::Synced {
            mark,
            inner: Box::new(self),
        }
    }

    fn sync_mark(&self) -> Option<&SyncMark> {
        match self {
            Self::Synced { mark, .. } => Some(mark),
            _ => None,
        }
    }
}

/// 标题旁「?」说明入口的文案：悬浮提示、对话框标题、正文（空行分段；段首
/// 「引导语：」/「Lead: 」加粗成小标题）与关闭按钮。
#[derive(Clone)]
pub(crate) struct Explain {
    pub hint: SharedString,
    pub title: SharedString,
    pub body: SharedString,
    pub close: SharedString,
}

/// 打开说明对话框（只读，正文可滚动）。
fn open_explain_dialog(explain: Explain, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let explain = explain.clone();
        dialog
            .title(dialog_title(explain.title.clone(), cx))
            .w(active_theme(cx).text_extent(560.))
            .content(move |content, _, cx| {
                let tokens = active_theme(cx).tokens().clone();
                let paragraphs = explain.body.split("\n\n").map(|paragraph| {
                    let (lead, text) = paragraph
                        .split_once('：')
                        .or_else(|| paragraph.split_once(": "))
                        .map_or((None, paragraph), |(lead, text)| (Some(lead), text));
                    v_flex()
                        .gap(tokens.spacing.xxs)
                        .when_some(lead, |this, lead| {
                            this.child(
                                body_text(cx)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(SharedString::from(lead.to_owned())),
                            )
                        })
                        .child(
                            body_text(cx)
                                .text_color(tokens.colors.muted_foreground)
                                .child(SharedString::from(text.trim().to_owned())),
                        )
                });
                content
                    .min_h_0()
                    .child(dialog_scroll_body(
                        "settings-explain-body",
                        Some(px(460.)),
                        v_flex()
                            .w_full()
                            .gap(tokens.spacing.md)
                            .children(paragraphs),
                        cx,
                    ))
                    .child(
                        dialog_footer(
                            None,
                            [fluxdown_ui_components::button(
                                "settings-explain-close",
                                explain.close.clone(),
                                ButtonVariant::Secondary,
                                cx,
                            )
                            .on_click(|_, window, cx| window.close_dialog(cx))
                            .into_any_element()],
                            cx,
                        )
                        .pt(tokens.spacing.sm),
                    )
            })
    });
}

/// 标题旁的云同步标记：同步中 = 强调色云，本机专属 = 弱化的斜线云；点击切换。
fn sync_mark_button(
    key: &SharedString,
    mark: &SyncMark,
    synced: bool,
    cx: &App,
) -> gpui::Stateful<Div> {
    let theme = active_theme(cx);
    let extended = theme.extended();
    let foreground = theme.tokens().colors.foreground;
    let hint = if synced {
        mark.on_hint.clone()
    } else {
        mark.off_hint.clone()
    };
    let toggle = mark.toggle.clone();
    div()
        .id(ElementId::from(SharedString::from(format!("{key}-sync"))))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(if synced {
            extended.colors.accent_text
        } else {
            extended.colors.text_tertiary
        })
        .hover(move |style| style.text_color(foreground))
        .tooltip(move |window, cx| tooltip_view(hint.clone(), window, cx))
        .on_click(move |_, window, cx| {
            // 行本身可点（开关整行切换），标记的点击不再传给行。
            cx.stop_propagation();
            toggle(synced, window, cx);
        })
        .child(
            Icon::new(if synced {
                FluxIcon::Cloud
            } else {
                FluxIcon::CloudOff
            })
            .size(extended.icon.sm),
        )
}

/// `width`：横排行为所在分组的控件宽度；`None` = 竖排行，字段占满行宽。
fn render_control(
    control: &Control,
    disabled: bool,
    key: &SharedString,
    width: Option<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    match control {
        Control::Custom(render) => render(disabled, key, window, cx),
        Control::Field(render) => render(disabled, key, width, window, cx),
        Control::Synced { inner, .. } => render_control(inner, disabled, key, width, window, cx),
        Control::Link { value, .. } => {
            let tokens = active_theme(cx).tokens();
            let icon = active_theme(cx).extended().icon.md;
            h_flex()
                .min_w_0()
                .gap(tokens.spacing.xs)
                .items_center()
                .text_color(tokens.colors.muted_foreground)
                .child(
                    body_text(cx)
                        .min_w_0()
                        .max_w(active_theme(cx).text_extent(WIDE_CONTROL_WIDTH))
                        .truncate()
                        .text_color(tokens.colors.muted_foreground)
                        .child(value.clone()),
                )
                .child(Icon::new(FluxIcon::ChevronRight).size(icon))
                .into_any_element()
        }
        Control::Switch { get, set } => {
            let checked = get(cx);
            let set = set.clone();
            // 整行也可点击切换：开关自身的点击到此为止，避免一次点击切换两次。
            div()
                .id(ElementId::from(SharedString::from(format!(
                    "{key}-switch-slot"
                ))))
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    Switch::new(ElementId::from(SharedString::from(format!("{key}-switch"))))
                        .checked(checked)
                        .disabled(disabled)
                        .on_click(move |checked: &bool, _, cx| set(*checked, cx)),
                )
                .into_any_element()
        }
        Control::Number {
            min,
            max,
            step,
            get,
            set,
            text,
        } => render_number_text(
            *min,
            *max,
            *step,
            get,
            set,
            disabled,
            key,
            width,
            text.clone(),
            window,
            cx,
        ),
        Control::Input { get, set, secret } => {
            render_input((get, set, *secret), disabled, key, width, window, cx)
        }
        Control::Dropdown { options, get, set } => dropdown_button(
            format!("{key}-dropdown"),
            options,
            get(cx),
            disabled,
            width,
            set.clone(),
            cx,
        ),
    }
}

thread_local! {
    /// 下拉按钮最近一次 prepaint 的宽度（按按钮 id）；只在打开菜单时读取，不参与 render。
    static DROPDOWN_TRIGGER_WIDTHS: RefCell<HashMap<SharedString, Pixels>> =
        RefCell::new(HashMap::new());
}

/// 下拉选择按钮：当前值显示为 label，菜单项带勾选态；供 [`Control::Dropdown`]
/// 与需要自定义值映射的分区（如 User-Agent 预设）共用同一视觉。
/// `min_width`：最小宽度（文案更长时自然撑开）；`None` 占满父容器。
/// 展开的菜单右缘与按钮对齐（同原生 select）：至少与按钮等宽，选项文案更长时向左加宽到
/// 容得下最长项（上限沿用菜单默认最大宽度）。按钮宽度在 prepaint 时按 `id` 记入
/// [`DROPDOWN_TRIGGER_WIDTHS`]，打开菜单时读取。不能用本次 render 新建的 `Rc`：点击后
/// 菜单在下一帧的 render 阶段构建，那时本帧的 prepaint 还没跑，读到的是空值。
pub(crate) fn dropdown_button(
    id: impl Into<SharedString>,
    options: &[(SharedString, SharedString)],
    current: SharedString,
    disabled: bool,
    min_width: Option<Pixels>,
    set: Setter<SharedString>,
    cx: &App,
) -> AnyElement {
    let label = options
        .iter()
        .find(|(value, _)| *value == current)
        .map_or_else(|| current.clone(), |(_, label)| label.clone());
    let options = options.to_vec();
    let id: SharedString = id.into();
    let button = Button::new(ElementId::from(id.clone()))
        .outline()
        .control(cx);
    let button = dropdown_trigger(button, label, cx)
        .disabled(disabled)
        .map(|this| match min_width {
            Some(width) => this.min_w(width),
            None => this.w_full(),
        })
        .dropdown_menu_with_anchor(Anchor::TopRight, {
            let id = id.clone();
            move |menu, _, _| {
                let width = DROPDOWN_TRIGGER_WIDTHS
                    .with_borrow(|widths| widths.get(&id).copied())
                    .unwrap_or(px(0.));
                let menu = if width > px(0.) {
                    menu.min_w(width)
                } else {
                    menu
                };
                let current = current.clone();
                let set = set.clone();
                options.iter().fold(menu, |menu, (value, label)| {
                    let checked = *value == current;
                    let value = value.clone();
                    let set = set.clone();
                    menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(checked)
                            .on_click(move |_, _, cx| set(value.clone(), cx)),
                    )
                })
            }
        });
    // 有最小宽度时 h_flex 不拉伸按钮、保留内容宽度；占满父容器时用块级 div，与原布局一致。
    match min_width {
        Some(_) => h_flex(),
        None => div().w_full(),
    }
    .on_children_prepainted(move |bounds, _, _| {
        if let Some(bounds) = bounds.first() {
            DROPDOWN_TRIGGER_WIDTHS.with_borrow_mut(|widths| {
                widths.insert(id.clone(), bounds.size.width);
            });
        }
    })
    .child(button)
    .into_any_element()
}

struct InputSlot {
    state: gpui::Entity<InputState>,
    /// 订阅回调读取的当前行 setter；每次 render 刷新，避免槽被别的行复用后写错键。
    set: Setter<SharedString>,
    last_synced: SharedString,
    _subscriptions: Vec<gpui::Subscription>,
}

impl InputSlot {
    fn commit_secret(&mut self, value: SharedString, cx: &mut App) {
        if self.last_synced.trim() != value.trim() {
            self.last_synced = value.clone();
            (self.set)(value, cx);
        }
    }
}

fn render_input(
    (get, set, secret): (&Getter<SharedString>, &Setter<SharedString>, bool),
    disabled: bool,
    key: &SharedString,
    width: Option<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let value = get(cx);
    let slot = window.use_keyed_state(
        ElementId::from(SharedString::from(format!("{key}-input"))),
        cx,
        {
            let value = value.clone();
            let set = set.clone();
            move |window, cx| {
                let state = cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(value.clone())
                        .masked(secret)
                });
                let subscription = cx.subscribe(
                    &state,
                    move |slot: &mut InputSlot, input, event: &InputEvent, cx| {
                        if secret {
                            if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                                slot.commit_secret(input.read(cx).value(), cx);
                            }
                        } else if matches!(event, InputEvent::Change) {
                            (slot.set)(input.read(cx).value(), cx);
                        }
                    },
                );
                let mut subscriptions = vec![subscription];
                if secret {
                    subscriptions.push(cx.on_release(|slot: &mut InputSlot, cx| {
                        slot.commit_secret(slot.state.read(cx).value(), cx);
                    }));
                }
                InputSlot {
                    state,
                    set,
                    last_synced: value,
                    _subscriptions: subscriptions,
                }
            }
        },
    );
    slot.update(cx, |slot, cx| {
        slot.set = set.clone();
        // Secret URLs have local drafts; rerenders with the same saved value
        // must not erase them before the user presses Enter or leaves the field.
        let changed = if secret {
            slot.last_synced.trim() != value.trim()
        } else {
            slot.state.read(cx).value().trim() != value.trim()
        };
        if changed {
            slot.last_synced = value.clone();
            slot.state.update(cx, |state, cx| {
                state.set_value(value, window, cx);
            });
        }
    });
    let state = slot.read(cx).state.clone();
    Input::new(&state)
        .control(cx)
        .disabled(disabled)
        .map(|this| match width {
            Some(width) => this.w(width),
            None => this.w_full(),
        })
        .into_any_element()
}

/// 订阅回调读取的当前行参数；每次 render 刷新，避免槽被别的行复用后写错键或用错钳制范围。
#[derive(Clone)]
struct NumberParams {
    min: f64,
    max: f64,
    step: f64,
    set: Setter<f64>,
}

struct NumberSlot {
    state: gpui::Entity<InputState>,
    placeholder: SharedString,
    current: f64,
    params: Rc<RefCell<NumberParams>>,
    _subscriptions: Vec<gpui::Subscription>,
}

/// `width`：数字框宽度；`None` 占满父容器。
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_number(
    min: f64,
    max: f64,
    step: f64,
    get: &Getter<f64>,
    set: &Setter<f64>,
    disabled: bool,
    key: &SharedString,
    width: Option<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    render_number_unit(
        min, max, step, get, set, disabled, key, width, None, window, cx,
    )
}

/// 数字输入，`unit` 显示在框内右侧（步进按钮之前）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_number_unit(
    min: f64,
    max: f64,
    step: f64,
    get: &Getter<f64>,
    set: &Setter<f64>,
    disabled: bool,
    key: &SharedString,
    width: Option<Pixels>,
    unit: Option<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let text = NumberText { unit, zero: None };
    render_number_text(
        min, max, step, get, set, disabled, key, width, text, window, cx,
    )
}

/// 数字框里除数值外的文字。
#[derive(Clone, Default)]
pub(crate) struct NumberText {
    /// 框内右侧的单位。
    pub unit: Option<SharedString>,
    /// 0 的含义（如「不限」）：值为 0 时框内留空并以占位文字显示它，清空输入即写入 0。
    pub zero: Option<SharedString>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_number_text(
    min: f64,
    max: f64,
    step: f64,
    get: &Getter<f64>,
    set: &Setter<f64>,
    disabled: bool,
    key: &SharedString,
    width: Option<Pixels>,
    text: NumberText,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let NumberText { unit, zero } = text;
    let blank_zero = zero.is_some();
    let value = get(cx);
    let slot = window.use_keyed_state(
        ElementId::from(SharedString::from(format!("{key}-number"))),
        cx,
        {
            let params = Rc::new(RefCell::new(NumberParams {
                min,
                max,
                step,
                set: set.clone(),
            }));
            move |window, cx| {
                let state = cx.new(|cx| {
                    InputState::new(window, cx).default_value(number_text(value, blank_zero))
                });
                let subscriptions = vec![
                    cx.subscribe_in(&state, window, {
                        let params_step = params.clone();
                        move |slot: &mut NumberSlot, state, event: &NumberInputEvent, window, cx| {
                            let NumberInputEvent::Step(action) = event;
                            // 越界或不可解析的草稿（如删空后）从当前已提交值起步。
                            let current = state
                                .read(cx)
                                .value()
                                .parse::<f64>()
                                .ok()
                                .filter(|v| v.is_finite())
                                .unwrap_or(slot.current);
                            let NumberParams {
                                min,
                                max,
                                step,
                                set,
                            } = params_step.borrow().clone();
                            let next = if *action == StepAction::Increment {
                                current + step
                            } else {
                                current - step
                            }
                            .clamp(min, max);
                            state.update(cx, |state, cx| {
                                state.set_value(
                                    SharedString::from(number_text(next, blank_zero)),
                                    window,
                                    cx,
                                );
                            });
                            slot.current = next;
                            set(next, cx);
                        }
                    }),
                    cx.subscribe_in(&state, window, {
                        let params_change = params.clone();
                        move |slot: &mut NumberSlot, state, event: &InputEvent, window, cx| {
                            let text = state.read(cx).value();
                            let rewrite =
                                |value: f64,
                                 state: &gpui::Entity<InputState>,
                                 window: &mut Window,
                                 cx: &mut gpui::Context<NumberSlot>| {
                                    state.update(cx, |state, cx| {
                                        state.set_value(
                                            SharedString::from(number_text(value, blank_zero)),
                                            window,
                                            cx,
                                        );
                                    });
                                };
                            match event {
                                // 失焦 / 回车才收尾：越界钳到最小 / 最大值并提交，
                                // 不可解析的草稿（空串、`-`）回显当前值。
                                InputEvent::Blur | InputEvent::PressEnter { .. } => {
                                    let Some(parsed) = parse_number(&text, blank_zero) else {
                                        rewrite(slot.current, state, window, cx);
                                        return;
                                    };
                                    let NumberParams { min, max, set, .. } =
                                        params_change.borrow().clone();
                                    let clamped = parsed.clamp(min, max);
                                    if (clamped - slot.current).abs() >= f64::EPSILON {
                                        slot.current = clamped;
                                        set(clamped, cx);
                                    }
                                    if text.as_str() != number_text(clamped, blank_zero) {
                                        rewrite(clamped, state, window, cx);
                                    }
                                }
                                InputEvent::Change => {
                                    // 输入中只提交范围内的值；越界与不可解析的中间态（删空、
                                    // 输到一半的 `1`）不改写文本，留待失焦 / 回车。
                                    let Some(parsed) =
                                        text.parse::<f64>().ok().filter(|v| v.is_finite())
                                    else {
                                        return;
                                    };
                                    let NumberParams { min, max, set, .. } =
                                        params_change.borrow().clone();
                                    if (min..=max).contains(&parsed)
                                        && (parsed - slot.current).abs() >= f64::EPSILON
                                    {
                                        slot.current = parsed;
                                        set(parsed, cx);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }),
                ];
                NumberSlot {
                    state,
                    placeholder: SharedString::default(),
                    current: value,
                    params,
                    _subscriptions: subscriptions,
                }
            }
        },
    );
    let zero = zero.unwrap_or_default();
    slot.update(cx, |slot, cx| {
        // `NumberInput::placeholder` 不参与渲染，占位文字要写进输入状态。
        if slot.placeholder != zero {
            slot.placeholder = zero.clone();
            slot.state
                .update(cx, |state, cx| state.set_placeholder(zero, window, cx));
        }
        *slot.params.borrow_mut() = NumberParams {
            min,
            max,
            step,
            set: set.clone(),
        };
        if (slot.current - value).abs() >= f64::EPSILON {
            slot.current = value;
            slot.state.update(cx, |state, cx| {
                state.set_value(
                    SharedString::from(number_text(value, blank_zero)),
                    window,
                    cx,
                );
            });
        }
    });
    let state = slot.read(cx).state.clone();
    let suffix = unit.map(|unit| meta_text(cx).flex_shrink_0().child(unit));
    NumberInput::new(&state)
        .control(cx)
        .disabled(disabled)
        .when_some(suffix, |this, suffix| this.suffix(suffix))
        .map(|this| match width {
            Some(width) => this.w(width),
            None => this.w_full(),
        })
        .into_any_element()
}

/// 数字框的回显文本；`blank_zero` 时 0 显示为空，由占位文字说明含义。
fn number_text(value: f64, blank_zero: bool) -> String {
    if blank_zero && value == 0. {
        String::new()
    } else {
        format_number(value)
    }
}

/// 失焦 / 回车时解析草稿；`blank_zero` 时空串即 0。
fn parse_number(text: &str, blank_zero: bool) -> Option<f64> {
    if blank_zero && text.trim().is_empty() {
        return Some(0.);
    }
    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

/// 数字输入的回显文本：整数不显示小数位（`3` 而非 `3.0`）；步进累加的浮点噪声
/// （`1.3 - 1` = `0.30000000000000004`）不外显，最多 9 位小数并去掉尾随 0。
fn format_number(value: f64) -> String {
    let text = format!("{value:.9}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::format_number;

    #[test]
    fn number_text_hides_float_step_noise() {
        assert_eq!(format_number(1.3 - 1.0), "0.3");
        assert_eq!(format_number(0.1 + 0.2), "0.3");
        assert_eq!(format_number(1.3 + 1.0), "2.3");
        assert_eq!(format_number(1024.0), "1024");
        assert_eq!(format_number(1.5), "1.5");
        assert_eq!(format_number(0.0), "0");
        assert_eq!(format_number(-0.0000000001), "0");
    }
}
