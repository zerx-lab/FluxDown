//! 网格布局的任务卡片:大图标 + 徽标、名称两行省略、来源信息、进度条、信息清单、
//! 底栏(状态 + 操作)。

use fluxdown_protocol::OfflineTaskDto;
use fluxdown_ui_components::{card, tabular_numbers, tooltip_view};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{h_flex, v_flex};

use crate::{strings, view::OfflineView};

/// 卡片图标底块与文件格式图标边长(随文字缩放)。
const ICON_TILE: f32 = 44.;
const FILE_ICON: f32 = 34.;

impl OfflineView {
    pub(super) fn render_card(
        &self,
        task: &OfflineTaskDto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.task_view(task, cx);
        let icon = self.task_icon(&view, ICON_TILE, FILE_ICON, window, cx);
        let badges = self.task_badges(&view, cx);
        let actions = self.render_actions(&view, cx);
        let bar = self.progress_bar(&view, cx);
        let status = self.status_line(&view, cx);
        let meta = self.meta_line(&view, cx);
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let caption = ext.caption;
        let id = view.id.clone();
        let open_id = id.clone();
        let deleting = view.deleting;
        let selected = self.selection.contains(&id);
        let selected_bg = tokens.colors.primary.opacity(0.08);
        let checkbox = self.task_checkbox(&view, cx);
        let hover = if selected {
            selected_bg
        } else {
            ext.colors.row_hover
        };
        let muted = tokens.colors.muted_foreground;
        let dash = SharedString::from("-");

        // 信息清单:大小 / 来源,再按阶段补速度与剩余时间或完成时间、用时、平均速度,最后保留期限。
        let mut facts: Vec<(SharedString, SharedString, Hsla)> = Vec::with_capacity(6);
        facts.push((
            self.t(strings::COL_SIZE, cx),
            view.progress_text
                .clone()
                .or_else(|| view.size.clone())
                .unwrap_or_else(|| dash.clone()),
            muted,
        ));
        facts.push((self.t(strings::INFO_SOURCE, cx), view.source.clone(), muted));
        if view.done {
            let rows = [
                (strings::INFO_FINISHED, view.finished.clone()),
                (strings::INFO_ELAPSED, view.elapsed.clone()),
                (strings::INFO_AVG_SPEED, view.avg_speed.clone()),
            ];
            for (key, value) in rows {
                if let Some(value) = value {
                    facts.push((self.t(key, cx), value, muted));
                }
            }
        } else if (view.failure.is_none() || view.failure_is_retry)
            && (view.speed.is_some() || view.eta.is_some())
        {
            facts.push((
                self.t(strings::COL_SPEED, cx),
                view.speed.clone().unwrap_or_else(|| dash.clone()),
                muted,
            ));
            facts.push((
                self.t(strings::COL_ETA, cx),
                view.eta.clone().unwrap_or_else(|| dash.clone()),
                muted,
            ));
        }
        if let Some((text, urgent)) = view.retention.clone() {
            facts.push((
                self.t(strings::COL_RETENTION, cx),
                text,
                if urgent { ext.colors.warning } else { muted },
            ));
        }
        let fact_rows = facts
            .into_iter()
            .map(|(label, value, color)| {
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(tokens.spacing.sm)
                    .text_size(caption.size)
                    .line_height(caption.line_height)
                    .child(
                        div()
                            .flex_none()
                            .text_color(ext.colors.text_tertiary)
                            .child(label),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_features(tabular_numbers())
                            .text_color(color)
                            .child(value),
                    )
            })
            .collect::<Vec<_>>();

        let subtitle = match view.failure.clone() {
            Some(text) => div()
                .id(SharedString::from(format!("offline-card-error-{id}")))
                .w_full()
                .min_w_0()
                .truncate()
                .text_size(caption.size)
                .line_height(caption.line_height)
                .text_color(if view.failure_is_retry {
                    ext.colors.warning
                } else {
                    ext.colors.status_failed
                })
                .tooltip({
                    let full = text.clone();
                    move |window, cx| tooltip_view(full.clone(), window, cx)
                })
                .child(text)
                .into_any_element(),
            None => meta,
        };

        // 名称固定占两行高度,同一行卡片的信息清单对齐。
        let title_height = tokens.typography.sm.line_height * 2.;

        card(cx)
            .id(SharedString::from(format!("offline-card-{id}")))
            .w_full()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .cursor_pointer()
            .when(selected, |card| {
                card.bg(selected_bg).border_color(tokens.colors.primary)
            })
            .hover(move |style| style.bg(hover))
            .when(deleting, |card| card.opacity(0.6))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.task_clicked(open_id.clone(), event, window, cx);
            }))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .flex_1()
                    .gap(tokens.spacing.sm)
                    .p(tokens.spacing.md)
                    .child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .justify_between()
                            .gap(tokens.spacing.sm)
                            .child(icon)
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_end()
                                    .gap(tokens.spacing.xs)
                                    .children(badges)
                                    .child(checkbox),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(tokens.spacing.xxs)
                            .child(
                                div()
                                    .id(SharedString::from(format!("offline-card-title-{id}")))
                                    .w_full()
                                    .min_w_0()
                                    .h(title_height)
                                    .overflow_hidden()
                                    .line_clamp(2)
                                    .text_size(tokens.typography.sm.size)
                                    .line_height(tokens.typography.sm.line_height)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tokens.colors.foreground)
                                    .tooltip({
                                        let full = view.title.clone();
                                        move |window, cx| tooltip_view(full.clone(), window, cx)
                                    })
                                    .child(view.title.clone()),
                            )
                            .child(subtitle),
                    )
                    .when_some(bar, |column, bar| column.child(bar))
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(tokens.spacing.xxs)
                            .pt(tokens.spacing.xs)
                            .border_t(ext.stroke.thin)
                            .border_color(ext.colors.hairline)
                            .children(fact_rows),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(tokens.spacing.sm)
                    .px(tokens.spacing.md)
                    .py(tokens.spacing.sm)
                    .border_t(ext.stroke.thin)
                    .border_color(ext.colors.hairline)
                    .bg(tokens.colors.muted.opacity(0.35))
                    .child(div().min_w_0().flex_1().child(status))
                    .child(actions),
            )
            .into_any_element()
    }
}
