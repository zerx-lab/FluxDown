//! 就绪态页面主体:任务工具栏(筛选、布局切换)、多选操作栏、列表 / 网格、空状态、加载更多。

use fluxdown_ui_components::{
    BusyExt as _, ControlExt as _, FluxIcon, IconControlExt as _, card, segmented_tabs,
    tabular_numbers,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, ParentElement, SharedString, Styled,
    Window, canvas, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Disableable as _, Icon, Selectable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex, v_flex,
};

use crate::{
    model::{
        layout::{Columns, Layout, grid_columns},
        list::TaskFilter,
        selection::CheckState,
    },
    pages::CONTENT_MAX_WIDTH,
    strings,
    view::OfflineView,
};

/// 网格卡片的最小宽度(随文字缩放)。
const CARD_MIN_WIDTH: f32 = 248.;

impl OfflineView {
    pub(super) fn render_ready(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        vec![self.render_task_section(window, cx)]
    }

    fn render_task_section(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let visible = self.list.visible(self.filter);
        let toolbar = self.render_toolbar(cx);
        let selection_bar = (!self.selection.is_empty() && !visible.is_empty())
            .then(|| self.render_selection_bar(cx));
        let body = if visible.is_empty() {
            self.render_empty(cx)
        } else {
            match self.layout {
                Layout::List => self.render_table(&visible, window, cx),
                Layout::Grid => self.render_grid(&visible, window, cx),
            }
        };
        let width_cell = self.body_width.clone();
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        // 量任务区宽度(决定表格列与网格列数):变化后补一帧重绘。
        let measure = canvas(
            move |bounds, window, _| {
                let width = bounds.size.width;
                if (width - width_cell.get()).abs() > px(1.) {
                    width_cell.set(width);
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let more = self.list.next_cursor.is_some().then(|| {
            h_flex()
                .w_full()
                .justify_center()
                .child(
                    Button::new("offline-load-more")
                        .ghost()
                        .label(self.t(strings::LOAD_MORE, cx))
                        .control(cx)
                        .busy(self.loading_more)
                        .disabled(self.stale || self.loading_more)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_more(cx))),
                )
                .into_any_element()
        });
        v_flex()
            .relative()
            .w_full()
            .gap(tokens.spacing.md)
            .child(measure)
            .child(toolbar)
            .when_some(selection_bar, |column, bar| column.child(bar))
            .child(body)
            .when_some(more, |column, more| column.child(more))
            .into_any_element()
    }

    /// 左:筛选分段(带数量);右:列表 / 网格切换。
    fn render_toolbar(&self, cx: &Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let view = cx.weak_entity();
        let selected = TaskFilter::ALL
            .iter()
            .position(|filter| *filter == self.filter)
            .unwrap_or(0);
        let tabs = segmented_tabs(
            "offline-filter",
            TaskFilter::ALL.iter().map(|filter| {
                self.with(
                    strings::FILTER_LABEL,
                    &[
                        ("label", &self.t(filter.label_key(), cx)),
                        ("count", &self.list.count(*filter).to_string()),
                    ],
                    cx,
                )
            }),
            selected,
            move |index, _, cx| {
                let Some(filter) = TaskFilter::ALL.get(index).copied() else {
                    return;
                };
                let Ok(()) = view.update(cx, |this, cx| {
                    if this.filter != filter {
                        this.filter = filter;
                        this.prune_selection();
                        cx.notify();
                    }
                }) else {
                    // 页面已释放,不再切换筛选。
                    return;
                };
            },
            cx,
        );
        let layout_button = |layout: Layout, icon: FluxIcon, key: &'static str| {
            let label = self.t(key, cx);
            Button::new(SharedString::from(format!(
                "offline-layout-{}",
                layout.pref_value()
            )))
            .ghost()
            .icon(Icon::new(icon).size(ext.icon.md))
            .control_icon(cx)
            .selected(self.layout == layout)
            .tooltip(label)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_layout(layout, cx);
            }))
        };
        let switch = h_flex()
            .flex_none()
            .items_center()
            .gap(tokens.spacing.xxs)
            .p(tokens.spacing.xxs)
            .rounded(tokens.radius.md)
            .bg(tokens.colors.muted)
            .child(layout_button(
                Layout::List,
                FluxIcon::Rows3,
                strings::LAYOUT_LIST,
            ))
            .child(layout_button(
                Layout::Grid,
                FluxIcon::LayoutGrid,
                strings::LAYOUT_GRID,
            ));
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x(tokens.spacing.md)
            .gap_y(tokens.spacing.sm)
            .child(div().min_w_0().child(tabs))
            .child(switch)
            .into_any_element()
    }

    /// 表头 / 操作栏的全选勾选框:三态,点击在全选与清空之间切换。
    pub(super) fn select_all_checkbox(&self, id: &'static str, cx: &Context<Self>) -> AnyElement {
        let state = self.selection_state();
        let view = cx.weak_entity();
        div()
            .flex_none()
            .flex()
            .items_center()
            .child(
                Checkbox::new(id)
                    .checked(state == CheckState::All)
                    .indeterminate(state == CheckState::Some)
                    .accessibility_label(self.t(strings::SELECT_ALL, cx))
                    .on_click(move |_, _, cx| {
                        let Ok(()) = view.update(cx, |this, cx| this.toggle_all(cx)) else {
                            // 页面已释放,不再切换选择。
                            return;
                        };
                    }),
            )
            .into_any_element()
    }

    /// 有选中任务时的操作栏:数量、全选、复制来源链接、删除、取消选择。
    fn render_selection_bar(&self, cx: &Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let all = self.selection_state() == CheckState::All;
        let deleting_all = self
            .list
            .visible_ids(self.filter)
            .into_iter()
            .filter(|id| self.selection.contains(id))
            .all(|id| self.deleting.contains(id));
        let count = self.with(
            strings::SELECTED_COUNT,
            &[("count", &self.selection.len().to_string())],
            cx,
        );
        let actions = h_flex()
            .flex_none()
            .items_center()
            .gap(tokens.spacing.xs)
            .when(!all, |row| {
                row.child(
                    Button::new("offline-selection-all")
                        .ghost()
                        .label(self.t(strings::SELECT_ALL, cx))
                        .control(cx)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_all(cx))),
                )
            })
            .child(
                Button::new("offline-selection-copy")
                    .ghost()
                    .icon(Icon::new(FluxIcon::Copy).size(ext.icon.md))
                    .label(self.t(strings::COPY_SOURCE, cx))
                    .control(cx)
                    .disabled(!self.selection_has_source())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.copy_selected_sources(cx);
                    })),
            )
            .child(
                Button::new("offline-selection-delete")
                    .danger()
                    .icon(Icon::new(FluxIcon::Trash2).size(ext.icon.md))
                    .label(self.t(strings::DELETE, cx))
                    .control(cx)
                    .busy(deleting_all)
                    .disabled(self.stale || deleting_all)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.confirm_delete_selected(window, cx);
                    })),
            )
            .child(
                Button::new("offline-selection-clear")
                    .ghost()
                    .icon(Icon::new(FluxIcon::X).size(ext.icon.md))
                    .control_icon(cx)
                    .tooltip(self.t(strings::CLEAR_SELECTION, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.clear_selection(cx))),
            );
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x(tokens.spacing.md)
            .gap_y(tokens.spacing.xs)
            .px(tokens.spacing.md)
            .py(tokens.spacing.xs)
            .rounded(tokens.radius.md)
            .bg(tokens.colors.primary.opacity(0.08))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(tokens.typography.sm.size)
                    .line_height(tokens.typography.sm.line_height)
                    .font_weight(FontWeight::MEDIUM)
                    .font_features(tabular_numbers())
                    .text_color(tokens.colors.foreground)
                    .child(count),
            )
            .child(actions)
            .into_any_element()
    }

    /// 任务区可用宽度(px):量到之前按内容区最大宽度估计。
    fn body_available(&self, cx: &Context<Self>) -> f32 {
        let theme = active_theme(cx);
        let measured = f32::from(self.body_width.get());
        if measured > 0. {
            measured
        } else {
            f32::from(theme.text_extent(CONTENT_MAX_WIDTH))
        }
    }

    fn render_table(
        &self,
        visible: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 没有进行中的任务时不显示速度 / 剩余时间两列。
        let live = visible.iter().any(|index| {
            self.list
                .items
                .get(*index)
                .is_some_and(|task| !task.phase.is_terminal())
        });
        let columns = {
            let theme = active_theme(cx);
            let scale = f32::from(theme.text_extent(1.)).max(0.01);
            let padding = 2. * f32::from(theme.tokens().spacing.md);
            Columns::fit((self.body_available(cx) - padding) / scale, live)
        };
        let header = self.render_table_header(columns, cx);
        let rows = visible
            .iter()
            .enumerate()
            .filter_map(|(position, index)| {
                self.list
                    .items
                    .get(*index)
                    .map(|task| self.render_row(task, position, columns, window, cx))
            })
            .collect::<Vec<_>>();
        card(cx)
            .w_full()
            .overflow_hidden()
            .child(v_flex().w_full().child(header).children(rows))
            .into_any_element()
    }

    fn render_grid(
        &self,
        visible: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (columns, gap) = {
            let theme = active_theme(cx);
            let gap = theme.tokens().spacing.md;
            (
                grid_columns(
                    self.body_available(cx),
                    f32::from(theme.text_extent(CARD_MIN_WIDTH)),
                    f32::from(gap),
                ),
                gap,
            )
        };
        let cards = visible
            .iter()
            .filter_map(|index| {
                self.list
                    .items
                    .get(*index)
                    .map(|task| self.render_card(task, window, cx))
            })
            .collect::<Vec<_>>();
        div()
            .w_full()
            .grid()
            .grid_cols(u16::try_from(columns).unwrap_or(u16::MAX))
            .gap(gap)
            .children(cards)
            .into_any_element()
    }

    /// 空状态:没有任何任务时引导新建(带「新建任务」按钮);筛选后为空时提示换个筛选。
    fn render_empty(&self, cx: &Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let none_at_all = self.list.items.is_empty();
        let (icon, title, body) = if none_at_all {
            (
                FluxIcon::CloudCog,
                strings::EMPTY_TITLE,
                strings::EMPTY_BODY,
            )
        } else {
            (
                FluxIcon::ListFilter,
                strings::EMPTY_FILTER_TITLE,
                strings::EMPTY_FILTER_BODY,
            )
        };
        let action = none_at_all.then(|| {
            Button::new("offline-empty-new")
                .primary()
                .icon(Icon::new(FluxIcon::Plus).size(ext.icon.md))
                .label(self.t(strings::NEW_TASK, cx))
                .control(cx)
                .disabled(self.stale)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.open_create_dialog(window, cx);
                }))
        });
        card(cx)
            .w_full()
            .px(tokens.spacing.lg)
            .py(tokens.spacing.xl)
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    .gap(tokens.spacing.xs)
                    .child(
                        Icon::new(icon)
                            .size(ext.icon.lg)
                            .text_color(ext.colors.text_tertiary),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .text_center()
                            .text_size(tokens.typography.sm.size)
                            .line_height(tokens.typography.sm.line_height)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.colors.foreground)
                            .child(self.t(title, cx)),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .text_center()
                            .text_size(tokens.typography.xs.size)
                            .line_height(tokens.typography.xs.line_height)
                            .font_features(tabular_numbers())
                            .text_color(tokens.colors.muted_foreground)
                            .child(self.t(body, cx)),
                    )
                    .when_some(action, |column, action| {
                        column.child(div().pt(tokens.spacing.sm).child(action))
                    }),
            )
            .into_any_element()
    }
}
