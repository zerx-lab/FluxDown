//! 页头:标题 + 一行说明,右侧紧凑额度指示(云端空间、本月取回)、刷新、「新建任务」;以及连接中断提示条。

use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, FluxIcon, loading_icon_button, tabular_numbers, tooltip_view,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, div, px, relative,
};
use gpui_component::{
    Disableable as _, Icon,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};

use crate::{
    model::format::{QuotaUsage, delivery_usage, quota_usage, short_datetime},
    strings,
    view::{Gate, OfflineView},
};

/// 额度细进度条尺寸(宽随文字缩放)。
const QUOTA_BAR_WIDTH: f32 = 56.;
const QUOTA_BAR_HEIGHT: f32 = 4.;
/// 占用达到这个比例就用警示色。
const QUOTA_WARN_FRACTION: f32 = 0.9;

impl OfflineView {
    pub(super) fn render_heading(&self, cx: &Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let ext = theme.extended();
        let title = ext.title;
        let ready = self.gate == Gate::Ready;
        let label = self.t(strings::REFRESH, cx);
        let refresh = loading_icon_button(
            "offline-refresh",
            label.clone(),
            Icon::new(FluxIcon::RotateCw).size(ext.icon.md),
            ButtonVariant::Ghost,
            self.refreshing,
            cx,
        )
        .tooltip(move |window, cx| tooltip_view(label.clone(), window, cx))
        .disabled(self.refreshing || self.stale || self.gate == Gate::SignedOut)
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_clicked(cx)));
        let new_task = Button::new("offline-new-task")
            .primary()
            .icon(Icon::new(FluxIcon::Plus).size(ext.icon.md))
            .label(self.t(strings::NEW_TASK, cx))
            .control(cx)
            .disabled(self.stale)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.open_create_dialog(window, cx);
            }));
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x(tokens.spacing.md)
            .gap_y(tokens.spacing.sm)
            .child(
                v_flex()
                    .flex_1()
                    .min_w(theme.text_extent(240.))
                    .gap(tokens.spacing.xxs)
                    .child(
                        div()
                            .truncate()
                            .text_size(title.size)
                            .line_height(title.line_height)
                            .font_weight(title.weight)
                            .text_color(tokens.colors.foreground)
                            .child(self.t(strings::TITLE, cx)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(tokens.typography.xs.size)
                            .line_height(tokens.typography.xs.line_height)
                            .text_color(tokens.colors.muted_foreground)
                            .child(self.t(strings::SUBTITLE, cx)),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(tokens.spacing.sm)
                    .children(ready.then(|| self.render_quota(cx)).flatten())
                    .children(ready.then(|| self.render_delivery(cx)).flatten())
                    .child(refresh)
                    .children(ready.then_some(new_task)),
            )
            .into_any_element()
    }

    /// agent 连接中断:页面保留最后一次数据,所有写操作不可用。
    pub(super) fn render_stale_notice(&self, cx: &Context<Self>) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let xs = tokens.typography.xs;
        div()
            .flex_none()
            .w_full()
            .px(tokens.spacing.lg)
            .py(tokens.spacing.xs + tokens.spacing.xxs)
            .bg(theme.extended().colors.warning.opacity(0.1))
            .text_size(xs.size)
            .line_height(xs.line_height)
            .text_color(theme.extended().colors.warning)
            .child(self.t(strings::STALE_NOTICE, cx))
            .into_any_element()
    }

    /// 紧凑额度指示:云图标 + 已用 / 共 + 细进度条;悬停显示保留天数与并发上限。
    fn render_quota(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let quota = self.quota.as_ref()?;
        let usage = quota_usage(quota);
        let near_full = usage.over || usage.fraction >= QUOTA_WARN_FRACTION;
        let text = self.with(
            strings::QUOTA_COMPACT,
            &[("used", &usage.used), ("total", &usage.total)],
            cx,
        );
        let mut tip: Vec<SharedString> = Vec::with_capacity(4);
        tip.push(self.t(strings::QUOTA_TITLE, cx));
        if quota.retention_days > 0 {
            tip.push(self.with(
                strings::QUOTA_RETENTION,
                &[("days", &quota.retention_days.to_string())],
                cx,
            ));
        }
        if quota.max_concurrent > 0 {
            tip.push(self.with(
                strings::QUOTA_CONCURRENT,
                &[("n", &quota.max_concurrent.to_string())],
                cx,
            ));
        }
        if near_full {
            tip.push(self.t(strings::QUOTA_NEAR_FULL, cx));
        }
        Some(quota_chip(
            "offline-quota",
            FluxIcon::Cloud,
            text,
            &usage,
            near_full,
            &tip,
            cx,
        ))
    }

    /// 本月取回指示:下载图标 + 「本月取回 已用 / 额度」+ 细进度条;悬停显示计量口径与重置时间。
    /// 云端没有提供每月取回额度(旧版服务端)时不显示。
    fn render_delivery(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let quota = self.quota.as_ref()?;
        let usage = delivery_usage(quota)?;
        let near_full = usage.over || usage.fraction >= QUOTA_WARN_FRACTION;
        let text = self.with(
            strings::DELIVERY_COMPACT,
            &[("used", &usage.used), ("total", &usage.total)],
            cx,
        );
        let mut tip: Vec<SharedString> = Vec::with_capacity(4);
        tip.push(self.t(strings::DELIVERY_TITLE, cx));
        tip.push(self.t(strings::DELIVERY_RULE, cx));
        if let Some(at) = quota
            .delivery_resets_at
            .as_deref()
            .and_then(|raw| short_datetime(raw, &self.now))
        {
            tip.push(self.with(strings::DELIVERY_RESETS, &[("at", &at)], cx));
        }
        if quota.delivery_monthly_bytes == 0 {
            tip.push(self.t(strings::DELIVERY_NONE, cx));
        } else if usage.over {
            tip.push(self.t(strings::DELIVERY_EXHAUSTED, cx));
        }
        Some(quota_chip(
            "offline-delivery",
            FluxIcon::Download,
            text,
            &usage,
            near_full,
            &tip,
            cx,
        ))
    }
}

/// 紧凑额度指示的公共外观:图标 + 文字 + 细进度条,悬停逐行显示 `tip`;`warn` 时整体用警示色。
fn quota_chip(
    id: &'static str,
    icon: FluxIcon,
    text: SharedString,
    usage: &QuotaUsage,
    warn: bool,
    tip: &[SharedString],
    cx: &gpui::App,
) -> AnyElement {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let ext = theme.extended();
    let caption = ext.caption;
    let (tone, fill) = if warn {
        (ext.colors.warning, ext.colors.warning)
    } else {
        (tokens.colors.muted_foreground, ext.colors.progress_fill)
    };
    let tip = SharedString::from(
        tip.iter()
            .map(SharedString::as_ref)
            .collect::<Vec<&str>>()
            .join("\n"),
    );
    h_flex()
        .id(id)
        .flex_none()
        .items_center()
        .gap(tokens.spacing.xs)
        .px(tokens.spacing.xs)
        .child(Icon::new(icon).size(ext.icon.md).text_color(tone))
        .child(
            div()
                .flex_none()
                .text_size(caption.size)
                .line_height(caption.line_height)
                .font_features(tabular_numbers())
                .text_color(tone)
                .child(text),
        )
        .child(
            div()
                .flex_none()
                .w(theme.text_extent(QUOTA_BAR_WIDTH))
                .h(px(QUOTA_BAR_HEIGHT))
                .rounded_full()
                .overflow_hidden()
                .bg(ext.colors.progress_track)
                .child(
                    div()
                        .h_full()
                        .w(relative(usage.fraction.clamp(0., 1.)))
                        .rounded_full()
                        .bg(fill),
                ),
        )
        .tooltip(move |window, cx| tooltip_view(tip.clone(), window, cx))
        .into_any_element()
}
