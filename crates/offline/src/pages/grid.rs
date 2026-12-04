//! 网格布局的任务卡片:大图标、名称两行省略、次行信息、进度条或状态、底部操作。

use fluxdown_protocol::OfflineTaskDto;
use fluxdown_ui_components::{card, tabular_numbers, tooltip_view};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{h_flex, v_flex};

use crate::{dialogs::fetch::FilesMode, strings, view::OfflineView};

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
        let live_text = {
            // 下载中:速度 · 剩余时间;其余留空。
            let mut parts: Vec<SharedString> = Vec::with_capacity(2);
            parts.extend(view.speed.clone());
            if let Some(eta) = view.eta.clone() {
                parts.push(self.with(strings::ETA_LEFT, &[("time", &eta)], cx));
            }
            (!parts.is_empty()).then(|| {
                SharedString::from(
                    parts
                        .iter()
                        .map(SharedString::as_ref)
                        .collect::<Vec<&str>>()
                        .join(" \u{b7} "),
                )
            })
        };
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        let caption = ext.caption;
        let id = view.id.clone();
        let open_id = id.clone();
        let deleting = view.deleting;
        // 状态行:完成 / 失败显示保留倒计时,下载中显示进度文本。
        let detail = view
            .retention
            .clone()
            .map(|(text, urgent)| {
                (
                    text,
                    if urgent {
                        ext.colors.warning
                    } else {
                        ext.colors.text_tertiary
                    },
                )
            })
            .or_else(|| {
                view.progress_text
                    .clone()
                    .map(|text| (text, tokens.colors.muted_foreground))
            })
            .or_else(|| {
                view.size
                    .clone()
                    .map(|text| (text, tokens.colors.muted_foreground))
            });
        let third = live_text
            .map(|text| (text, tokens.colors.muted_foreground))
            .or(detail);
        let hover = ext.colors.row_hover;

        card(cx)
            .id(SharedString::from(format!("offline-card-{id}")))
            .w_full()
            .min_w_0()
            .p(tokens.spacing.md)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .when(deleting, |card| card.opacity(0.6))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.open_files(open_id.clone(), FilesMode::Details, window, cx);
            }))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(tokens.spacing.sm)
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
                                    .justify_end()
                                    .gap(tokens.spacing.xs)
                                    .children(badges),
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
                            .child(match view.failure.clone() {
                                Some(text) => div()
                                    .id(SharedString::from(format!("offline-card-error-{id}")))
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(caption.size)
                                    .line_height(caption.line_height)
                                    .text_color(ext.colors.status_failed)
                                    .tooltip({
                                        let full = text.clone();
                                        move |window, cx| tooltip_view(full.clone(), window, cx)
                                    })
                                    .child(text)
                                    .into_any_element(),
                                None => div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(caption.size)
                                    .line_height(caption.line_height)
                                    .font_features(tabular_numbers())
                                    .text_color(ext.colors.text_tertiary)
                                    .child(view.meta.clone())
                                    .into_any_element(),
                            }),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .gap(tokens.spacing.xxs)
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .gap(tokens.spacing.xs)
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(caption.size)
                                            .line_height(caption.line_height)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(view.tone)
                                            .child(view.status.clone()),
                                    )
                                    .when_some(view.percent.clone(), |row, text| {
                                        row.child(
                                            div()
                                                .flex_none()
                                                .text_size(caption.size)
                                                .line_height(caption.line_height)
                                                .font_features(tabular_numbers())
                                                .text_color(tokens.colors.muted_foreground)
                                                .child(text),
                                        )
                                    }),
                            )
                            .when_some(bar, |column, bar| column.child(bar))
                            .when_some(third, |column, (text, color)| {
                                column.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(caption.size)
                                        .line_height(caption.line_height)
                                        .font_features(tabular_numbers())
                                        .text_color(color)
                                        .child(text),
                                )
                            }),
                    )
                    .child(h_flex().w_full().justify_end().child(actions)),
            )
            .into_any_element()
    }
}
