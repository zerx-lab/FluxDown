//! 插件页共用的版式小积木：分隔线、标题 / 元信息文字、图标块、状态与风险标签、提示条、
//! 列表卡片、空状态。
//!
//! 规则与全应用一致：分隔线用 hairline；
//! 标题 sm MEDIUM；说明 / 元信息 xs + 二级文字色；状态色只取扩展 token
//! （成功 success、警示 warning、失败 destructive、进行中 primary）。

use std::rc::Rc;

use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, FluxIcon, StateLayer, card, dropdown_trigger, icon_button,
    tooltip_view, truncated_text,
};
use fluxdown_ui_theme::{FluxThemeState, active_theme};
use gpui::{
    Anchor, AnyElement, App, Div, ElementId, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement, Pixels, SharedString, StatefulInteractiveElement as _, Styled,
    Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{
    Icon, IconNamed, Sizable as _,
    button::Button,
    h_flex,
    link::Link,
    menu::{DropdownMenu as _, PopupMenuItem},
};

use crate::pages::Frame;

/// 插件页下拉选择的按钮宽度（随字号缩放的基准值）：同屏多个选择框等宽对齐。
const SELECT_WIDTH: f32 = 168.;
/// 下拉菜单最多同时显示的选项数（超出滚动）。
const SELECT_VISIBLE_OPTIONS: f32 = 8.;

/// 下拉选择（同原生 select）：定宽按钮，展开的菜单与按钮等宽、右缘对齐，选项与按钮同高。
/// `button` 由调用方设好 id / busy / disabled，`label` 是当前值；`options` = （值，显示名），
/// `current` 的选项带勾选。
pub(crate) fn select_button(
    button: Button,
    label: impl Into<SharedString>,
    options: Vec<(String, SharedString)>,
    current: Option<String>,
    on_select: impl Fn(String, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let theme = active_theme(cx);
    let width = theme.text_extent(SELECT_WIDTH);
    let height = theme.density().control;
    let on_select = Rc::new(on_select);
    dropdown_trigger(button.outline().control(cx), label, cx)
        .flex_none()
        .w(width)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            options.iter().fold(
                menu.min_w(width)
                    .max_w(width)
                    .scrollable(true)
                    .max_h(height * SELECT_VISIBLE_OPTIONS),
                |menu, (value, name)| {
                    let name = name.clone();
                    let value = value.clone();
                    let on_select = on_select.clone();
                    menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .h(height)
                                .flex()
                                .items_center()
                                .child(div().min_w_0().truncate().child(name.clone()))
                        })
                        .checked(current.as_deref() == Some(value.as_str()))
                        .on_click(move |_, window, cx| on_select(value.clone(), window, cx)),
                    )
                },
            )
        })
}

/// 卡片内的结构分隔线（hairline，`stroke.thin` 粗）。
pub(crate) fn divider(frame: Frame<'_>) -> Div {
    div()
        .w_full()
        .h(frame.extended.stroke.thin)
        .flex_none()
        .bg(frame.extended.colors.hairline)
}

/// 标题文字：sm MEDIUM 正文色。
pub(crate) fn title_text(text: impl Into<SharedString>, frame: Frame<'_>) -> Div {
    title_box(frame).child(text.into())
}

/// 标题样式的空容器，供自带省略的文字使用。
pub(crate) fn title_box(frame: Frame<'_>) -> Div {
    let sm = frame.tokens.typography.sm;
    div()
        .text_size(sm.size)
        .line_height(sm.line_height)
        .font_weight(FontWeight::MEDIUM)
        .text_color(frame.tokens.colors.foreground)
}

/// 正文文字：sm 正文色。
pub(crate) fn body_text(text: impl Into<SharedString>, frame: Frame<'_>) -> Div {
    let sm = frame.tokens.typography.sm;
    div()
        .text_size(sm.size)
        .line_height(sm.line_height)
        .text_color(frame.tokens.colors.foreground)
        .child(text.into())
}

/// 说明 / 元信息文字：xs 二级文字色。
pub(crate) fn meta_text(text: impl Into<SharedString>, frame: Frame<'_>) -> Div {
    let xs = frame.tokens.typography.xs;
    div()
        .text_size(xs.size)
        .line_height(xs.line_height)
        .text_color(frame.tokens.colors.muted_foreground)
        .child(text.into())
}

/// 单行元信息文字：放不下时省略，悬停显示全文。
pub(crate) fn truncated_meta(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    frame: Frame<'_>,
) -> Div {
    let xs = frame.tokens.typography.xs;
    div()
        .w_full()
        .truncate()
        .text_size(xs.size)
        .line_height(xs.line_height)
        .text_color(frame.tokens.colors.muted_foreground)
        .child(truncated_text(id, text))
}

/// 中性小胶囊（来源 / 版本 / 计数等标签）：caption 字号、muted 底、二级文字色、
/// `components.badge.radius` 圆角。
pub(crate) fn neutral_pill(text: impl Into<SharedString>, frame: Frame<'_>) -> Div {
    let caption = frame.extended.caption;
    div()
        .flex_none()
        .px(frame.tokens.spacing.sm)
        .py(frame.tokens.spacing.xxs)
        .rounded(frame.components.badge_radius)
        .bg(frame.tokens.colors.muted)
        .text_size(caption.size)
        .line_height(caption.line_height)
        .font_weight(FontWeight::MEDIUM)
        .text_color(frame.tokens.colors.muted_foreground)
        .child(text.into())
}

/// 状态行：`icon.md` 着色图标 + xs 文字（文字保持二级色，只有图标承载状态色）。
pub(crate) fn status_line(
    icon: impl IconNamed,
    color: Hsla,
    text: impl IntoElement,
    frame: Frame<'_>,
) -> Div {
    let xs = frame.tokens.typography.xs;
    h_flex()
        .gap(frame.tokens.spacing.sm)
        .items_start()
        .child(
            div()
                .flex_none()
                .h(xs.line_height)
                .flex()
                .items_center()
                .child(
                    Icon::new(icon)
                        .size(frame.extended.icon.md)
                        .text_color(color),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(xs.size)
                .line_height(xs.line_height)
                .text_color(frame.tokens.colors.muted_foreground)
                .child(text),
        )
}

/// 只读路径框：与输入框同高（统一控件档）、同描边；未选择时显示占位色文字。
/// 配合 `input_with_action` + 「浏览」按钮使用。
pub(crate) fn path_box(
    text: impl Into<SharedString>,
    placeholder: bool,
    theme: &FluxThemeState,
) -> Div {
    let tokens = theme.tokens();
    let sm = tokens.typography.sm;
    h_flex()
        .w_full()
        .h(theme.density().control)
        .px(tokens.spacing.md)
        .items_center()
        .rounded(tokens.radius.md)
        .border(theme.extended().stroke.thin)
        .border_color(tokens.colors.border)
        .bg(theme.raised(tokens.colors.background))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(sm.size)
                .line_height(sm.line_height)
                .text_color(if placeholder {
                    tokens.colors.muted_foreground
                } else {
                    tokens.colors.foreground
                })
                .child(text.into()),
        )
}

/// 状态色小胶囊：caption 字号，状态色文字 + 10% 同色底（失败 / 撤回等需要着色的状态）。
pub(crate) fn tone_pill(text: impl Into<SharedString>, color: Hsla, frame: Frame<'_>) -> Div {
    neutral_pill(text, frame)
        .bg(color.opacity(0.1))
        .text_color(color)
}

/// 风险等级的色调：`elevated` = warning，`full` = destructive，`standard` 无强调。
pub(crate) fn risk_color(risk: &str, frame: Frame<'_>) -> Option<Hsla> {
    match risk {
        "elevated" => Some(frame.extended.colors.warning),
        "full" => Some(frame.tokens.colors.destructive),
        _ => None,
    }
}

/// 风险等级的（名称，说明）文案键；未知等级按 standard。
pub(crate) fn risk_keys(risk: &str) -> (&'static str, &'static str) {
    match risk {
        "elevated" => ("pluginRiskElevated", "pluginRiskTooltipElevated"),
        "full" => ("pluginRiskFull", "pluginRiskTooltipFull"),
        _ => ("pluginRiskStandard", "pluginRiskTooltipStandard"),
    }
}

/// 风险等级标签（盾牌 + 名称，悬停给出说明）；`standard` 中性色。
pub(crate) fn risk_chip(
    id: impl Into<ElementId>,
    risk: &str,
    frame: Frame<'_>,
) -> gpui::Stateful<Div> {
    let color = risk_color(risk, frame);
    let (name_key, tip_key) = risk_keys(risk);
    let tip = SharedString::from(frame.translator.text(tip_key).to_owned());
    let name = frame.translator.text(name_key).to_owned();
    let chip = match color {
        Some(color) => tone_pill("", color, frame),
        None => neutral_pill("", frame),
    };
    let icon_color = color.unwrap_or(frame.tokens.colors.muted_foreground);
    chip.flex()
        .items_center()
        .gap(frame.tokens.spacing.xxs)
        .child(
            Icon::new(FluxIcon::Shield)
                .with_size(gpui_component::Size::Size(frame.extended.icon.sm))
                .text_color(icon_color),
        )
        .child(name)
        .id(id)
        .tooltip(move |window, cx| tooltip_view(tip.clone(), window, cx))
}

/// 按用途推断插件图标（标签、权限、名称与描述关键字）；推断不出用包裹图标。
pub(crate) fn plugin_glyph(
    name: &str,
    description: &str,
    tags: &[String],
    permissions: &[String],
    dev_mode: bool,
) -> FluxIcon {
    if dev_mode {
        return FluxIcon::Code;
    }
    if permissions.iter().any(|permission| permission == "archive") {
        return FluxIcon::Folder;
    }
    let haystack = std::iter::once(name)
        .chain([description])
        .chain(tags.iter().map(String::as_str))
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    let mentions = |words: &[&str]| {
        haystack
            .iter()
            .any(|text| words.iter().any(|word| text.contains(word)))
    };
    if mentions(&["music", "音乐", "歌曲"]) {
        FluxIcon::Music
    } else if mentions(&["网盘", "云盘", "cloud drive", "netdisk"]) {
        FluxIcon::Cloud
    } else if mentions(&["video", "视频", "youtube", "bilibili", "番剧"]) {
        FluxIcon::Film
    } else if mentions(&["图片", "图集", "image", "gallery"]) {
        FluxIcon::Image
    } else {
        FluxIcon::Package
    }
}

/// 图标块：圆角浅底上的线性图标；`dimmed` 表示插件未在运行。
pub(crate) fn tile(icon: FluxIcon, size: Pixels, dimmed: bool, frame: Frame<'_>) -> Div {
    let color = if dimmed {
        frame.extended.colors.text_tertiary
    } else {
        frame.tokens.colors.foreground
    };
    div()
        .flex_none()
        .size(size)
        .flex()
        .items_center()
        .justify_center()
        .rounded(frame.tokens.radius.md)
        .bg(frame.tokens.colors.muted)
        .child(
            Icon::new(icon)
                .with_size(gpui_component::Size::Size(size * 0.5))
                .text_color(color),
        )
}

/// 状态：圆点 + 文字。
pub(crate) fn status_dot(color: Hsla, text: impl Into<SharedString>, frame: Frame<'_>) -> Div {
    h_flex()
        .flex_none()
        .gap(frame.tokens.spacing.xs)
        .items_center()
        .child(
            div()
                .flex_none()
                .size(frame.tokens.spacing.xs + frame.tokens.spacing.xxs)
                .rounded_full()
                .bg(color),
        )
        .child(meta_text(text, frame))
}

/// 分区标题：可选计数与说明。
pub(crate) fn section_header(
    title: impl Into<SharedString>,
    count: Option<usize>,
    hint: Option<SharedString>,
    frame: Frame<'_>,
) -> Div {
    gpui_component::v_flex()
        .w_full()
        // 与上一块拉开距离；标题与行文字共用一条左边线。
        .pt(frame.tokens.spacing.md)
        .pl(frame.tokens.spacing.md)
        .gap(frame.tokens.spacing.xxs)
        .child(
            h_flex()
                .gap(frame.tokens.spacing.sm)
                .items_center()
                .child(title_text(title, frame))
                .children(count.map(|count| {
                    meta_text(count.to_string(), frame)
                        .font_features(fluxdown_ui_components::tabular_numbers())
                })),
        )
        .children(hint.map(|hint| meta_text(hint, frame)))
}

/// 仅图标的幽灵按钮 + 悬停提示（普通操作统一用它）。
pub(crate) fn action_icon(
    id: impl Into<ElementId>,
    icon: impl IconNamed,
    tooltip: impl Into<SharedString>,
    frame: Frame<'_>,
    cx: &App,
) -> fluxdown_ui_components::Button {
    let tooltip = tooltip.into();
    icon_button(
        id,
        tooltip.clone(),
        Icon::new(icon)
            .with_size(gpui_component::Size::Size(frame.extended.icon.md))
            .text_color(frame.tokens.colors.muted_foreground),
        ButtonVariant::Ghost,
        cx,
    )
    .tooltip(move |window, cx| tooltip_view(tooltip.clone(), window, cx))
}

/// 整条提示：浅色底 + 图标 + 文字，可带一个操作。
pub(crate) fn notice(
    color: Hsla,
    text: impl Into<SharedString>,
    action: Option<AnyElement>,
    frame: Frame<'_>,
) -> Div {
    h_flex()
        .w_full()
        .gap(frame.tokens.spacing.sm)
        .items_center()
        .px(frame.tokens.spacing.sm)
        .py(frame.tokens.spacing.xs)
        .rounded(frame.tokens.radius.md)
        .bg(color.opacity(0.08))
        .child(
            Icon::new(FluxIcon::TriangleAlert)
                .with_size(gpui_component::Size::Size(frame.extended.icon.sm))
                .text_color(color),
        )
        .child(
            meta_text(text, frame)
                .flex_1()
                .min_w_0()
                .text_color(frame.tokens.colors.foreground),
        )
        .children(action)
}

/// 主页链接：只有 http(s) 地址可点击（见 [`is_web_url`]），其余按文字显示；过长截断。
pub(crate) fn homepage_link(
    id: impl Into<ElementId>,
    homepage: &str,
    frame: Frame<'_>,
) -> Option<AnyElement> {
    let homepage = homepage.trim();
    if homepage.is_empty() {
        return None;
    }
    let xs = frame.tokens.typography.xs;
    let muted = frame.tokens.colors.muted_foreground;
    let text = display_url(homepage).to_owned();
    Some(if is_web_url(homepage) {
        Link::new(id)
            .href(homepage.to_owned())
            .min_w_0()
            .truncate()
            .text_size(xs.size)
            .line_height(xs.line_height)
            .text_color(muted)
            .text_decoration_color(muted.opacity(0.4))
            .child(text)
            .into_any_element()
    } else {
        meta_text(text, frame)
            .min_w_0()
            .truncate()
            .into_any_element()
    })
}

/// 列表卡片：一张 surface 卡片内纵向排列各行，行间 hairline 分隔。
pub(crate) fn list_card(rows: Vec<AnyElement>, frame: Frame<'_>, cx: &App) -> Div {
    card(cx)
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .children(rows.into_iter().enumerate().map(move |(index, row)| {
            div()
                .w_full()
                .when(index > 0, |this| this.child(divider(frame)))
                .child(row)
        }))
}

/// 列表行的悬停 / 按下底色层：放在带 `id` 与 `.relative()` 的行里作首个子元素。
pub(crate) fn row_layer(frame: Frame<'_>) -> StateLayer {
    StateLayer::new(gpui::px(0.)).hover(frame.extended.colors.row_hover)
}

/// 可点击卡片的悬停 / 按下底色层（圆角同卡片）。
pub(crate) fn card_layer(frame: Frame<'_>) -> StateLayer {
    StateLayer::new(frame.tokens.radius.lg)
        .hover(frame.extended.colors.row_hover)
        .press(frame.extended.colors.nav_selected)
}

/// 空状态：32px 图标（text_tertiary）+ sm MEDIUM 标题 + 可选 xs 说明，居中。
pub(crate) fn empty_state(
    icon: impl IconNamed,
    title: impl Into<SharedString>,
    desc: Option<SharedString>,
    frame: Frame<'_>,
) -> Div {
    let tokens = frame.tokens;
    gpui_component::v_flex()
        .w_full()
        .items_center()
        .justify_center()
        .gap(tokens.spacing.xs)
        .py(tokens.spacing.xl)
        .child(
            Icon::new(icon)
                .size(frame.extended.icon.lg * 2.)
                .text_color(frame.extended.colors.text_tertiary),
        )
        .child(title_text(title, frame).mt(tokens.spacing.xs))
        .children(desc.map(|desc| meta_text(desc, frame).text_center()))
}

/// 主页链接只对 http(s) 渲染为可点击链接：插件 manifest / 市场索引的 homepage 不可信，
/// `file://`、自定义协议等交给系统打开会触发本地文件或协议处理器。
pub(crate) fn is_web_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.trim().split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !rest.is_empty()
}

/// 主页地址的展示文本：去掉协议、`www.` 与末尾斜杠（`https://github.com/a/b/` → `github.com/a/b`）；
/// 链接目标仍用原地址。
pub(crate) fn display_url(url: &str) -> &str {
    let url = url.trim();
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let trimmed = rest.trim_end_matches('/');
    if trimmed.is_empty() { url } else { trimmed }
}

#[cfg(test)]
mod tests {
    use fluxdown_ui_components::FluxIcon;

    use super::{display_url, is_web_url, plugin_glyph};

    #[test]
    fn glyph_follows_purpose_and_falls_back() {
        let glyph = |name: &str, description: &str, permissions: &[&str], dev| {
            let permissions: Vec<String> = permissions.iter().map(|p| (*p).to_owned()).collect();
            plugin_glyph(name, description, &[], &permissions, dev)
        };
        assert_eq!(
            glyph(
                "账号直链",
                "把百度网盘和 bilibili 链接解析成直链",
                &[],
                false
            ),
            FluxIcon::Cloud
        );
        assert_eq!(
            glyph("YouTube Down", "Parse videos", &[], false),
            FluxIcon::Film
        );
        assert_eq!(
            glyph("归档", "视频归档", &["archive"], false),
            FluxIcon::Folder
        );
        assert_eq!(glyph("Video", "video", &[], true), FluxIcon::Code);
        assert_eq!(glyph("Mystery", "", &[], false), FluxIcon::Package);
    }

    #[test]
    fn display_url_drops_scheme_www_and_trailing_slash() {
        assert_eq!(
            display_url("https://github.com/zerx-lab/x/"),
            "github.com/zerx-lab/x"
        );
        assert_eq!(display_url("HTTP://www.example.com"), "example.com");
        assert_eq!(display_url("example.com/a"), "example.com/a");
        assert_eq!(display_url("https://"), "https://");
    }

    #[test]
    fn only_http_and_https_are_clickable() {
        assert!(is_web_url("https://example.com/plugin"));
        assert!(is_web_url("HTTP://example.com"));
        assert!(!is_web_url("file:///etc/passwd"));
        assert!(!is_web_url("javascript:alert(1)"));
        assert!(!is_web_url("myapp://open"));
        assert!(!is_web_url("https://"));
        assert!(!is_web_url("example.com"));
    }
}
