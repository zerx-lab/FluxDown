//! 设置页结构：分类页 → 子页 → 分组卡片 → 设置行 → 从属行。
//!
//! - 每个分类有一个主页面，少用的设置放子页，由主页面里的入口行（[`Control::Link`]）进入；
//! - 只在某项开启后才有意义的设置是它的从属行（[`SettingsRow::kids`]），主项打开时从下方分叉展开；
//! - 主页面首个分组带总开关时用 [`SettingsTab::gated`]：关闭后其余分组停用但仍可见；
//! - 同一分组内控件同宽，要更宽只能整组改（[`SettingsSection::width`]）。

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use fluxdown_ui_components::{
    Branch, BranchStyle, BranchTips, FluxIcon, Reveal, StateLayer, card, level_transition,
    tooltip_view,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Div, ElementId, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, canvas, div, point,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{Icon, h_flex, v_flex};

use super::{
    CONTENT_MAX_WIDTH, CONTROL_WIDTH, Control, Explain, ROW_MIN_PADDING, body_text, group_heading,
    meta_text, open_explain_dialog, render_control, sync_mark_button,
};

/// 自定义渲染：`(disabled, key, window, cx)`。
pub(super) type Renderer = Rc<dyn Fn(bool, &SharedString, &mut Window, &mut App) -> AnyElement>;
/// 字段渲染：`(disabled, key, width, window, cx)`；`width` = 所在分组的控件宽度，
/// `None` 表示竖排行（字段占满行宽）。
pub(super) type FieldRenderer =
    Rc<dyn Fn(bool, &SharedString, Option<Pixels>, &mut Window, &mut App) -> AnyElement>;

/// 悬停底块相对行的内缩，圆角不依赖卡片裁剪。
const HOVER_INSET: f32 = 3.;
/// 定位高亮的时长。
const FLASH: Duration = Duration::from_millis(1600);
/// 换页后滚动容器的尺寸要到下一帧才准确，定位滚动延后的帧数。
const FLASH_SCROLL_DELAY: u8 = 2;

/// 从搜索或外部直达某一行：滚动到视野中间并短暂高亮。
#[derive(Clone)]
pub(crate) struct Flash {
    /// 所在分组标题；同一页内不同分组可能有同名行。
    group: Option<SharedString>,
    row: SharedString,
    serial: u64,
    scroll: ScrollHandle,
    delay: Rc<Cell<u8>>,
}

impl Flash {
    pub(crate) fn new(
        group: Option<SharedString>,
        row: SharedString,
        serial: u64,
        scroll: ScrollHandle,
    ) -> Self {
        Self {
            group,
            row,
            serial,
            scroll,
            delay: Rc::new(Cell::new(FLASH_SCROLL_DELAY)),
        }
    }

    fn overlay(&self, cx: &App) -> impl IntoElement + use<> {
        let theme = active_theme(cx);
        let color = theme.tokens().colors.primary;
        let Self {
            serial,
            scroll,
            delay,
            ..
        } = self.clone();
        div()
            .absolute()
            .inset(px(HOVER_INSET))
            .rounded(theme.tokens().radius.md)
            .child(
                canvas(
                    move |bounds, window, _| {
                        let left = delay.get();
                        if left == 0 {
                            return;
                        }
                        delay.set(left - 1);
                        if left == 1 {
                            let shift = scroll.bounds().center().y - bounds.center().y;
                            let offset = scroll.offset();
                            let y = (offset.y + shift).clamp(-scroll.max_offset().y, px(0.));
                            scroll.set_offset(point(offset.x, y));
                        }
                        window.request_animation_frame();
                    },
                    |_, (), _, _| {},
                )
                .size_full(),
            )
            .with_animation(
                ElementId::from(("settings-flash", serial as usize)),
                Animation::new(FLASH),
                move |this, progress| this.bg(color.opacity(0.18 * (1. - progress))),
            )
    }
}

/// 一次渲染里各行共用的环境。
#[derive(Clone)]
struct RowEnv {
    width: Pixels,
    /// 所在分组被总开关停用。
    disabled: bool,
    flash: Option<Flash>,
    /// 所在分组不套卡片，行不留内边距。
    bare: bool,
}

/// 分组卡片内的一行。
#[derive(Clone)]
pub(crate) struct SettingsRow {
    pub(crate) title: SharedString,
    pub(crate) description: Option<SharedString>,
    /// 补充说明：标题旁的信息图标，悬停查看，点击在行内展开。
    help: Option<SharedString>,
    /// 标题旁的「?」入口；点击打开完整说明对话框。
    explain: Option<Explain>,
    keywords: Vec<SharedString>,
    disabled: bool,
    vertical: bool,
    /// `None` 表示整行自渲染（[`Self::custom`] / [`Self::custom_field`]）。
    control: Option<Control>,
    full: Option<FieldRenderer>,
    /// 行下方的附加区（随值动态出现的提示等）；每帧调用，可返回空元素。
    footer: Option<Renderer>,
    kids: Vec<SettingsRow>,
    kids_open: bool,
    /// 从属行单独出现在搜索结果里且主项未满足条件时的说明。
    kids_hint: SharedString,
    /// 子页入口行：子页自己有搜索条目，索引不重复收录。
    subpage: bool,
}

impl SettingsRow {
    pub(crate) fn new(title: impl Into<SharedString>, control: Control) -> Self {
        Self {
            title: title.into(),
            control: Some(control),
            ..Self::blank()
        }
    }

    fn blank() -> Self {
        Self {
            title: SharedString::default(),
            description: None,
            help: None,
            explain: None,
            keywords: Vec::new(),
            disabled: false,
            vertical: false,
            control: None,
            full: None,
            footer: None,
            kids: Vec::new(),
            kids_open: false,
            kids_hint: SharedString::default(),
            subpage: false,
        }
    }

    /// 整行自渲染（列表、按钮组等无「标题 + 控件」结构的行）。
    pub(crate) fn custom<F, E>(render: F) -> Self
    where
        E: IntoElement,
        F: Fn(bool, &SharedString, &mut Window, &mut App) -> E + 'static,
    {
        Self::custom_field(move |disabled, key, _, window, cx| render(disabled, key, window, cx))
    }

    /// 含一个字段的整行自渲染：闭包收到所在分组的控件宽度。
    pub(crate) fn custom_field<F, E>(render: F) -> Self
    where
        E: IntoElement,
        F: Fn(bool, &SharedString, Option<Pixels>, &mut Window, &mut App) -> E + 'static,
    {
        Self {
            full: Some(Rc::new(move |disabled, key, width, window, cx| {
                render(disabled, key, width, window, cx).into_any_element()
            })),
            ..Self::blank()
        }
    }

    #[must_use]
    pub(crate) fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    #[must_use]
    pub(crate) fn keywords<I, S>(mut self, keywords: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<SharedString>,
    {
        self.keywords.extend(keywords.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub(crate) fn subpage(mut self) -> Self {
        self.subpage = true;
        self
    }

    pub(crate) fn is_subpage(&self) -> bool {
        self.subpage
    }

    #[must_use]
    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// 控件换行到标题下方（长输入、编辑器、选择器）。
    #[must_use]
    pub(crate) fn vertical(mut self) -> Self {
        self.vertical = true;
        self
    }

    /// 补充说明：标题旁的信息图标，悬停查看，点击在行内展开。
    #[must_use]
    pub(crate) fn help(mut self, text: impl Into<SharedString>) -> Self {
        self.help = Some(text.into());
        self
    }

    /// 标题旁附加「?」说明入口：悬浮显示提示，点击打开说明对话框。
    #[must_use]
    pub(crate) fn explain(mut self, explain: Explain) -> Self {
        self.explain = Some(explain);
        self
    }

    /// 行下方附加区：在标题 / 控件之下渲染（与本行同属一格，不额外加分隔线）。
    #[must_use]
    pub(crate) fn footer<F, E>(mut self, render: F) -> Self
    where
        E: IntoElement,
        F: Fn(bool, &SharedString, &mut Window, &mut App) -> E + 'static,
    {
        self.footer = Some(Rc::new(move |disabled, key, window, cx| {
            render(disabled, key, window, cx).into_any_element()
        }));
        self
    }

    /// 从属行：`open` 时从本行下方分叉展开。`hint` 说明怎样才会出现（如「需先开启「做种」」），
    /// 搜索命中未展开的从属行时显示。
    #[must_use]
    pub(crate) fn kids(
        mut self,
        open: bool,
        hint: impl Into<SharedString>,
        rows: impl IntoIterator<Item = SettingsRow>,
    ) -> Self {
        self.kids = rows.into_iter().collect();
        self.kids_open = open;
        self.kids_hint = hint.into();
        self
    }

    pub(crate) fn kid_rows(&self) -> &[SettingsRow] {
        &self.kids
    }

    fn matches(&self, query: &str) -> bool {
        let hit = |text: &SharedString| text.to_lowercase().contains(query);
        hit(&self.title) || self.search_terms().any(hit)
    }

    /// 除标题外参与搜索的文本：描述、帮助说明、关键词。
    pub(crate) fn search_terms(&self) -> impl Iterator<Item = &SharedString> {
        self.description
            .iter()
            .chain(self.help.iter())
            .chain(self.explain.iter().map(|e| &e.body))
            .chain(self.keywords.iter())
    }

    /// 搜索命中的行：本行命中则整行（连同已展开的从属行）保留，否则只取命中的从属行。
    fn hits(&self, query: &str) -> Vec<SettingsRow> {
        if self.matches(query) {
            return vec![self.clone()];
        }
        self.kids
            .iter()
            .flat_map(|kid| kid.hits(query))
            .map(|mut kid| {
                if !self.kids_open {
                    kid.disabled = true;
                    kid.description = Some(self.kids_hint.clone());
                }
                kid
            })
            .collect()
    }

    /// 标题行：标题、信息图标、「?」入口、云同步标记。
    fn render_title(
        &self,
        key: &SharedString,
        tip: Option<(&BranchTips, usize)>,
        help_open: Option<&gpui::Entity<bool>>,
        cx: &App,
    ) -> Div {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let extended = theme.extended();
        let foreground = tokens.colors.foreground;
        let mut row = div()
            .relative()
            .flex()
            .items_center()
            .gap(tokens.spacing.xs)
            .children(tip.map(|(tips, index)| tips.tip(index)))
            .child(body_text(cx).min_w_0().child(self.title.clone()));
        if let Some((help, open)) = self.help.clone().zip(help_open.cloned()) {
            row = row.child(
                div()
                    .id(ElementId::from(SharedString::from(format!("{key}-help"))))
                    .flex()
                    .flex_none()
                    .cursor_pointer()
                    .text_color(extended.colors.text_tertiary)
                    .hover(move |style| style.text_color(foreground))
                    .tooltip(move |window, cx| tooltip_view(help.clone(), window, cx))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        open.update(cx, |open, cx| {
                            *open = !*open;
                            cx.notify();
                        });
                    })
                    .child(Icon::new(FluxIcon::Info).size(extended.icon.sm)),
            );
        }
        if let Some(explain) = self.explain.clone() {
            let hint = explain.hint.clone();
            row = row.child(
                div()
                    .id(ElementId::from(SharedString::from(format!(
                        "{key}-explain"
                    ))))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(theme.text_extent(14.))
                    .rounded_full()
                    .border_1()
                    .border_color(extended.colors.text_tertiary)
                    .text_color(extended.colors.text_tertiary)
                    .text_size(theme.text_extent(10.))
                    .line_height(theme.text_extent(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .hover(move |style| style.border_color(foreground).text_color(foreground))
                    .tooltip(move |window, cx| tooltip_view(hint.clone(), window, cx))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        open_explain_dialog(explain.clone(), window, cx);
                    })
                    .child("?"),
            );
        }
        if let Some(mark) = self.control.as_ref().and_then(Control::sync_mark)
            && let Some(synced) = (mark.state)(cx)
        {
            row = row.child(sync_mark_button(key, mark, synced, cx));
        }
        row
    }

    /// 行主体（不含从属行）。
    fn render_body(
        &self,
        key: &SharedString,
        env: &RowEnv,
        tip: Option<(&BranchTips, usize)>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let extended = theme.extended().colors;
        let radius = tokens.radius.md;
        let row_min_height = theme.density().control + px(ROW_MIN_PADDING);
        let title_min_width = theme.text_extent(160.);
        let disabled = self.disabled || env.disabled;
        let width = (!self.vertical).then_some(env.width);
        let opacity = level_transition(
            SharedString::from(format!("{key}-dim")),
            if disabled { 0.5 } else { 1. },
            window,
            cx,
        );
        let flash = env
            .flash
            .as_ref()
            .filter(|flash| flash.row == self.title)
            .map(|flash| flash.overlay(cx));
        let row = div()
            .id(ElementId::from(key.clone()))
            .relative()
            .w_full()
            .when(!env.bare, |this| {
                this.px(tokens.spacing.lg).py(tokens.spacing.sm)
            })
            .opacity(opacity)
            .children(flash);

        if let Some(full) = self.full.clone() {
            return row
                .children(tip.map(|(tips, index)| tips.tip(index)))
                .child(full(disabled, key, width, window, cx))
                .into_any_element();
        }

        // 开关与入口行整行可点；底块由状态层淡入淡出。
        let activate = self
            .control
            .as_ref()
            .and_then(Control::row_action)
            .filter(|_| !disabled);
        let row = row.when_some(activate, |this, activate| {
            this.cursor_pointer()
                .child(
                    StateLayer::new(radius)
                        .hover(extended.nav_hover)
                        .press(extended.nav_selected)
                        .inset(px(HOVER_INSET)),
                )
                .on_click(move |_, window, cx| activate(window, cx))
        });

        let help_open = self.help.is_some().then(|| {
            window.use_keyed_state(
                ElementId::from(SharedString::from(format!("{key}-help-open"))),
                cx,
                |_, _| false,
            )
        });
        let help = self
            .help
            .clone()
            .zip(help_open.as_ref())
            .map(|(help, open)| {
                let progress = level_transition(
                    SharedString::from(format!("{key}-help-level")),
                    if *open.read(cx) { 1. } else { 0. },
                    window,
                    cx,
                );
                Reveal::new(
                    SharedString::from(format!("{key}-help-body")),
                    progress,
                    meta_text(cx)
                        .pt(tokens.spacing.xxs)
                        .opacity(progress)
                        .child(help),
                )
            });
        let control = self
            .control
            .clone()
            .map(|control| render_control(&control, disabled, key, width, window, cx));
        let label = v_flex()
            .w_full()
            .min_w_0()
            .gap(tokens.spacing.xxs)
            .child(self.render_title(key, tip, help_open.as_ref(), cx))
            .children(
                self.description
                    .clone()
                    .map(|description| meta_text(cx).child(description)),
            )
            .children(help);
        let footer = self
            .footer
            .clone()
            .map(|footer| footer(disabled, key, window, cx));
        if self.vertical {
            return row
                .child(
                    v_flex()
                        .relative()
                        .w_full()
                        .py(tokens.spacing.xs)
                        .gap(tokens.spacing.sm)
                        .child(label)
                        .children(control.map(|control| div().w_full().child(control)))
                        .children(footer),
                )
                .into_any_element();
        }
        let line = div()
            .w_full()
            .flex()
            .items_center()
            .gap(tokens.spacing.xl)
            // 标题列保底宽度；控件列可收缩，避免宽控件把说明挤成一列。
            .child(div().flex_1().min_w(title_min_width).child(label))
            .children(control.map(|control| div().min_w_0().child(control)));
        row.flex()
            .items_center()
            .min_h(row_min_height)
            .child(v_flex().relative().w_full().child(line).children(footer))
            .into_any_element()
    }

    fn render(
        &self,
        key: SharedString,
        env: &RowEnv,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let body = self.render_body(&key, env, None, window, cx);
        if self.kids.is_empty() {
            return body;
        }
        let theme = active_theme(cx);
        let indent = BranchStyle::indent(cx);
        let bottom = theme.tokens().spacing.sm;
        let style = BranchStyle::new(theme.tokens().spacing.lg, cx);
        let kids = self.kids.clone();
        let count = kids.len();
        let env = RowEnv {
            disabled: env.disabled || self.disabled,
            ..env.clone()
        };
        let branch_id = SharedString::from(format!("{key}-kids"));
        let branch = Branch::new(
            branch_id,
            self.kids_open,
            count,
            style,
            move |tips, window, cx| {
                kids.iter()
                    .enumerate()
                    .map(|(index, kid)| {
                        let kid_key = SharedString::from(format!("{key}/{}", kid.title));
                        let hover = tips.clone();
                        div()
                            .id(ElementId::from(SharedString::from(format!(
                                "{kid_key}-kid"
                            ))))
                            .w_full()
                            // 行自带左内边距，外层只补齐到从属缩进；悬停底块因此从线的右侧开始。
                            .pl(indent)
                            .when(index + 1 == count, |this| this.pb(bottom))
                            .on_hover(move |hovered, _, cx| {
                                hover.set_hovered(index, *hovered, cx);
                            })
                            .child(kid.render_body(&kid_key, &env, Some((tips, index)), window, cx))
                            .into_any_element()
                    })
                    .collect()
            },
        );
        v_flex()
            .w_full()
            .child(body)
            .child(branch)
            .into_any_element()
    }
}

/// 小节标题行右侧操作控件的渲染器。
type SectionAction = Rc<dyn Fn(&mut App) -> AnyElement>;

/// 一组设置：可选小节标题 + 一张卡片（行间发丝线）。
#[derive(Clone)]
pub(crate) struct SettingsSection {
    title: Option<SharedString>,
    subtitle: Option<SharedString>,
    rows: Vec<SettingsRow>,
    /// 本组控件宽度（100% 基准值）。
    width: f32,
    /// 不套卡片（自带边框的提示条等）。
    bare: bool,
    /// 标题行右侧的操作控件（如关闭按钮）；只在有标题时渲染。
    action: Option<SectionAction>,
}

impl SettingsSection {
    pub(crate) fn new() -> Self {
        Self {
            title: None,
            subtitle: None,
            rows: Vec::new(),
            width: CONTROL_WIDTH,
            bare: false,
            action: None,
        }
    }

    #[must_use]
    pub(crate) fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    #[must_use]
    pub(crate) fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// 整组控件改用此宽度（路径、命令等长输入）。
    #[must_use]
    pub(crate) fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// 不套卡片，行内容自带外框。
    #[must_use]
    pub(crate) fn bare(mut self) -> Self {
        self.bare = true;
        self
    }

    /// 标题行右侧的操作控件（见 [`Self::action`] 字段）。
    #[must_use]
    pub(crate) fn action(mut self, render: impl Fn(&mut App) -> AnyElement + 'static) -> Self {
        self.action = Some(Rc::new(render));
        self
    }

    #[must_use]
    pub(crate) fn row(mut self, row: SettingsRow) -> Self {
        self.rows.push(row);
        self
    }

    #[must_use]
    pub(crate) fn rows(mut self, rows: impl IntoIterator<Item = SettingsRow>) -> Self {
        self.rows.extend(rows);
        self
    }

    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 小节标题（搜索索引用作面包屑与补充文本）。
    pub(crate) fn heading(&self) -> Option<&SharedString> {
        self.title.as_ref()
    }

    /// 参与搜索的全部行，从属行紧跟主项。
    pub(crate) fn searchable_rows(&self) -> impl Iterator<Item = &SettingsRow> {
        self.rows
            .iter()
            .flat_map(|row| std::iter::once(row).chain(row.kid_rows()))
    }

    /// 首行标题（整行自渲染的行可能没有标题）。
    pub(crate) fn first_title(&self) -> Option<SharedString> {
        self.rows
            .first()
            .map(|row| row.title.clone())
            .filter(|title| !title.is_empty())
    }

    fn heading_matches(&self, query: &str) -> bool {
        self.title
            .iter()
            .chain(&self.subtitle)
            .any(|text| text.to_lowercase().contains(query))
    }

    fn has_hits(&self, query: &str) -> bool {
        self.heading_matches(query) || self.searchable_rows().any(|row| row.matches(query))
    }

    fn filtered(&self, query: &str) -> Option<Self> {
        let rows: Vec<SettingsRow> = if self.heading_matches(query) {
            self.rows.clone()
        } else {
            self.rows.iter().flat_map(|row| row.hits(query)).collect()
        };
        (!rows.is_empty()).then(|| Self {
            rows,
            ..self.clone()
        })
    }

    pub(crate) fn render(
        &self,
        key: &str,
        index: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.render_with(key, index, false, None, window, cx)
    }

    fn render_with(
        &self,
        key: &str,
        index: usize,
        disabled: bool,
        flash: Option<&Flash>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let hairline = theme.extended().colors.hairline;
        let env = RowEnv {
            width: theme.text_extent(self.width),
            bare: self.bare,
            disabled,
            flash: flash.filter(|flash| flash.group == self.title).cloned(),
        };
        let mut card = if self.bare { div() } else { card(cx) }
            .flex()
            .flex_col()
            .w_full();
        // 行 key 必须在行增减 / 搜索过滤后保持稳定：用小节标题 + 行标题（重名按出现序号区分），
        // 否则输入槽会按位置下标被别的设置项复用。
        let section_title: &str = self.title.as_deref().unwrap_or("");
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (row_index, row) in self.rows.iter().enumerate() {
            if row_index > 0 {
                card = card.child(
                    div()
                        .w_full()
                        .h(px(1.))
                        .px(tokens.spacing.lg)
                        .child(div().size_full().bg(hairline)),
                );
            }
            let occurrence = seen.entry(&*row.title).or_insert(0);
            let row_key = SharedString::from(format!(
                "{key}-{index}-{section_title}-{}#{occurrence}",
                row.title
            ));
            *occurrence += 1;
            card = card.child(row.render(row_key, &env, window, cx));
        }

        let action = self.action.as_ref().map(|render| render(cx));
        let heading = (self.title.is_some() || self.subtitle.is_some()).then(|| {
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(tokens.spacing.sm)
                // 分组标题与行标题共用一条左边线。
                .pl(tokens.spacing.lg)
                .pr(tokens.spacing.xs)
                .pb(tokens.spacing.sm)
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(tokens.spacing.xxs)
                        .children(
                            self.title
                                .clone()
                                .map(|title| group_heading(cx).child(title)),
                        )
                        .children(
                            self.subtitle
                                .clone()
                                .map(|subtitle| meta_text(cx).child(subtitle)),
                        ),
                )
                .children(action)
        });

        v_flex()
            .w_full()
            .children(heading)
            .child(card)
            .into_any_element()
    }
}

/// 分类的一页：主页面（`id` 为空串）或子页。
#[derive(Clone)]
pub(crate) struct SettingsTab {
    pub(crate) id: &'static str,
    /// 子页标题；主页面用分类标题。
    pub(crate) label: SharedString,
    sections: Vec<SettingsSection>,
    /// 由 capability 注入的整页视图（账户 / 插件）。
    view: Option<gpui::AnyView>,
    /// 注入视图占满内容区高度并自管滚动（宿主不再包滚动容器）。
    fill: bool,
    /// 不受 [`CONTENT_MAX_WIDTH`] 限制（列表 / 表格类）。
    wide: bool,
    /// 总开关已关闭：首个分组以外的分组全部停用。
    gated_off: bool,
    /// 页标题右侧的操作（如「添加分类」）。
    action: Option<SectionAction>,
}

impl SettingsTab {
    pub(crate) fn new(id: &'static str, label: impl Into<SharedString>) -> Self {
        Self {
            id,
            label: label.into(),
            sections: Vec::new(),
            view: None,
            fill: false,
            wide: false,
            gated_off: false,
            action: None,
        }
    }

    #[must_use]
    pub(crate) fn section(mut self, section: SettingsSection) -> Self {
        if !section.is_empty() {
            self.sections.push(section);
        }
        self
    }

    #[must_use]
    pub(crate) fn sections<I: IntoIterator<Item = SettingsSection>>(self, sections: I) -> Self {
        sections.into_iter().fold(self, Self::section)
    }

    /// 注入 capability 的整页视图；[`Self::section`] 加的分组排在它下方。
    #[must_use]
    pub(crate) fn view(mut self, view: gpui::AnyView) -> Self {
        self.view = Some(view);
        self
    }

    /// 注入视图占满内容区高度、由视图自管滚动（固定头部 + 局部滚动）。
    #[must_use]
    pub(crate) fn fill_height(mut self) -> Self {
        self.fill = self.view.is_some();
        self
    }

    /// 内容占满可用宽度（列表 / 表格类需要横向空间）。
    #[must_use]
    pub(crate) fn wide(mut self) -> Self {
        self.wide = true;
        self
    }

    /// 首个分组是总开关：`on` 为假时其余分组停用但仍可见。
    #[must_use]
    pub(crate) fn gated(mut self, on: bool) -> Self {
        self.gated_off = !on;
        self
    }

    /// 页标题右侧的操作。
    #[must_use]
    pub(crate) fn action(mut self, render: impl Fn(&mut App) -> AnyElement + 'static) -> Self {
        self.action = Some(Rc::new(render));
        self
    }

    /// 定位 `group` 分组里的行 `row` 时实际能看到的行：未展开的从属行落到它的主项上。
    pub(crate) fn visible_row(
        &self,
        group: Option<&SharedString>,
        row: &SharedString,
    ) -> Option<SharedString> {
        self.sections
            .iter()
            .filter(|section| section.title.as_ref() == group)
            .flat_map(|section| &section.rows)
            .find_map(|parent| {
                if &parent.title == row {
                    return Some(row.clone());
                }
                parent.kids.iter().any(|kid| &kid.title == row).then(|| {
                    if parent.kids_open {
                        row.clone()
                    } else {
                        parent.title.clone()
                    }
                })
            })
    }

    pub(crate) fn render_action(&self, cx: &mut App) -> Option<AnyElement> {
        self.action.as_ref().map(|render| render(cx))
    }

    /// 本页的分组（注入整页视图时为空）。
    pub(crate) fn section_list(&self) -> &[SettingsSection] {
        &self.sections
    }

    pub(crate) fn fills_height(&self) -> bool {
        self.fill
    }

    /// 内容最大宽度；`None` = 占满。
    pub(crate) fn max_width(&self, cx: &App) -> Option<Pixels> {
        (!self.wide).then(|| active_theme(cx).text_extent(CONTENT_MAX_WIDTH))
    }

    /// 命中查询的分组；`query` 须为小写非空。被总开关停用的分组仍停用。
    pub(crate) fn hits(&self, query: &str) -> Vec<SettingsSection> {
        self.sections
            .iter()
            .enumerate()
            .filter_map(|(index, section)| {
                let mut section = section.filtered(query)?;
                if self.gated_off && index > 0 {
                    for row in &mut section.rows {
                        row.disabled = true;
                    }
                }
                Some(section)
            })
            .collect()
    }

    pub(crate) fn render(
        &self,
        key: &str,
        flash: Option<&Flash>,
        window: &mut Window,
        cx: &mut App,
    ) -> Div {
        if let Some(view) = self.view.clone().filter(|_| self.fill) {
            return v_flex().size_full().min_h_0().child(view);
        }
        let gap = active_theme(cx).tokens().spacing.xl;
        let mut column = v_flex()
            .w_full()
            .gap(gap)
            .children(self.view.clone().map(|view| div().w_full().child(view)));
        for (index, section) in self.sections.iter().enumerate() {
            let disabled = self.gated_off && index > 0;
            column = column.child(section.render_with(key, index, disabled, flash, window, cx));
        }
        column
    }
}

/// 侧栏分组。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavGroup {
    /// 置顶，无标题。
    Account,
    App,
    Download,
    Network,
    System,
}

impl NavGroup {
    /// 分组标题文案键。
    pub(crate) const fn title_key(self) -> Option<&'static str> {
        match self {
            Self::Account => None,
            Self::App => Some("settingsNavApp"),
            Self::Download => Some("settingsNavDownload"),
            Self::Network => Some("settingsNavNetwork"),
            Self::System => Some("settingsNavSystem"),
        }
    }
}

/// 一个设置分类：首个 [`SettingsTab`] 是主页面，其余是子页。
pub(crate) struct SettingsPage {
    pub(crate) key: &'static str,
    pub(crate) title: SharedString,
    pub(crate) group: NavGroup,
    /// 额外的搜索词（旧分类名、同义词）。
    pub(crate) keywords: SharedString,
    icon: Icon,
    tabs: Vec<SettingsTab>,
}

impl SettingsPage {
    pub(crate) fn new(
        key: &'static str,
        group: NavGroup,
        title: impl Into<SharedString>,
        icon: impl Into<Icon>,
    ) -> Self {
        Self {
            key,
            title: title.into(),
            group,
            keywords: SharedString::default(),
            icon: icon.into(),
            tabs: Vec::new(),
        }
    }

    #[must_use]
    pub(crate) fn keywords(mut self, keywords: impl Into<SharedString>) -> Self {
        self.keywords = keywords.into();
        self
    }

    /// 主页面的分组。
    #[must_use]
    pub(crate) fn sections<I: IntoIterator<Item = SettingsSection>>(self, sections: I) -> Self {
        self.tab(SettingsTab::new("", SharedString::default()).sections(sections))
    }

    #[must_use]
    pub(crate) fn tab(mut self, tab: SettingsTab) -> Self {
        self.tabs.push(tab);
        self
    }

    pub(crate) fn nav_icon(&self) -> Icon {
        self.icon.clone()
    }

    pub(crate) fn tabs(&self) -> &[SettingsTab] {
        &self.tabs
    }

    /// 指定子页；未知 id 回退主页面。
    pub(crate) fn tab_or_main(&self, id: &str) -> Option<&SettingsTab> {
        self.tabs
            .iter()
            .find(|tab| tab.id == id)
            .or_else(|| self.tabs.first())
    }

    /// 分类名、同义词或任一设置行命中查询（小写）。
    pub(crate) fn has_hits(&self, query: &str) -> bool {
        self.title_matches(query)
            || self
                .tabs
                .iter()
                .any(|tab| tab.sections.iter().any(|section| section.has_hits(query)))
    }

    /// 分类名或同义词命中查询（小写）。
    pub(crate) fn title_matches(&self, query: &str) -> bool {
        self.title.to_lowercase().contains(query) || self.keywords.to_lowercase().contains(query)
    }
}

#[cfg(test)]
mod tests {
    use super::{Control, SettingsRow, SettingsSection, SettingsTab};
    use gpui::SharedString;

    fn switch(title: &str) -> SettingsRow {
        SettingsRow::new(title.to_owned(), Control::switch(|_| false, |_, _| {}))
    }

    fn titles(sections: &[SettingsSection]) -> Vec<SharedString> {
        sections
            .iter()
            .flat_map(|section| section.rows.iter().map(|row| row.title.clone()))
            .collect()
    }

    fn tab(open: bool) -> SettingsTab {
        SettingsTab::new("", "").section(
            SettingsSection::new()
                .title("Seeding")
                .row(switch("Seed").kids(open, "Turn on Seed first", [switch("Ratio")]))
                .row(switch("Other")),
        )
    }

    #[test]
    fn closed_kid_is_found_with_a_reason_and_cannot_be_changed() {
        let hits = tab(false).hits("ratio");
        assert_eq!(titles(&hits), ["Ratio"]);
        let row = &hits[0].rows[0];
        assert!(row.disabled);
        assert_eq!(row.description.as_deref(), Some("Turn on Seed first"));
    }

    #[test]
    fn open_kid_is_found_as_an_ordinary_row() {
        let hits = tab(true).hits("ratio");
        assert_eq!(titles(&hits), ["Ratio"]);
        assert!(!hits[0].rows[0].disabled);
        assert!(hits[0].rows[0].description.is_none());
    }

    #[test]
    fn parent_hit_keeps_its_kids_and_heading_hit_keeps_every_row() {
        let parent = tab(true).hits("seed");
        assert_eq!(titles(&parent), ["Seed", "Other"]);
        assert_eq!(parent[0].rows[0].kid_rows().len(), 1);
        assert_eq!(titles(&tab(true).hits("other")), ["Other"]);
        assert!(tab(true).hits("nothing").is_empty());
    }
}
