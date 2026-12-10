//! 页面主体的非就绪状态:首次加载骨架、未登录、未开通、加载失败。
//!
//! 这些状态都占一张卡的位置,切换时页头与滚动容器不动。

use std::time::Duration;

use fluxdown_ui_components::{BusyExt as _, ControlExt as _, FluxIcon, card};
use fluxdown_ui_theme::active_theme;
use gpui::{
    Animation, AnimationExt as _, AnyElement, ClickEvent, Context, FontWeight, IntoElement,
    ParentElement, SharedString, Styled, div, pulsating_between, px,
};
use gpui_component::{
    Disableable as _, Icon,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};

use crate::{strings, view::OfflineView};

/// 骨架闪动周期与最低不透明度。
const SKELETON_PERIOD: Duration = Duration::from_millis(1600);
const SKELETON_MIN_OPACITY: f32 = 0.45;

impl OfflineView {
    /// 首次加载:工具栏与任务列表各一块与真实内容近似高度的骨架,不显示空状态。
    pub(super) fn render_loading(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let colors = theme.extended().colors;
        let block = |width: gpui::Length, height: gpui::Pixels| {
            div()
                .w(width)
                .h(height)
                .rounded(tokens.radius.sm)
                .bg(colors.progress_track)
        };
        let toolbar = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(block(theme.text_extent(280.).into(), px(28.)))
            .child(block(theme.text_extent(64.).into(), px(28.)));
        let rows = card(cx)
            .w_full()
            .child(v_flex().children((0..3).map(|index| {
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(tokens.spacing.md)
                    .px(tokens.spacing.md)
                    .py(tokens.spacing.sm + tokens.spacing.xxs)
                    .child(block(theme.text_extent(32.).into(), theme.text_extent(32.)))
                    .child(
                        v_flex()
                            .flex_1()
                            .gap(tokens.spacing.xs)
                            .child(block(
                                gpui::relative(if index % 2 == 0 { 0.5 } else { 0.35 }).into(),
                                px(12.),
                            ))
                            .child(block(gpui::relative(0.25).into(), px(10.))),
                    )
            })));
        vec![
            v_flex()
                .w_full()
                .gap(tokens.spacing.lg)
                .child(toolbar)
                .child(rows)
                .with_animation(
                    "offline-skeleton",
                    Animation::new(SKELETON_PERIOD)
                        .repeat()
                        .with_easing(pulsating_between(SKELETON_MIN_OPACITY, 1.)),
                    |column, delta| column.opacity(delta),
                )
                .into_any_element(),
        ]
    }

    pub(super) fn render_signed_out(&self, cx: &Context<Self>) -> AnyElement {
        let action = Button::new("offline-sign-in")
            .primary()
            .label(self.t(strings::SIGN_IN, cx))
            .control(cx)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                (this.host.open_account)(window, cx);
            }));
        self.state_card(
            FluxIcon::CloudOff,
            self.t(strings::SIGNED_OUT_TITLE, cx),
            self.t(strings::SIGNED_OUT_BODY, cx),
            action.into_any_element(),
            cx,
        )
    }

    pub(super) fn render_disabled(&self, cx: &Context<Self>) -> AnyElement {
        let action = Button::new("offline-view-plans")
            .primary()
            .label(self.t(strings::VIEW_PLANS, cx))
            .control(cx)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                (this.host.open_plan_purchase)(window, cx);
            }));
        self.state_card(
            FluxIcon::Gem,
            self.t(strings::DISABLED_TITLE, cx),
            self.t(strings::DISABLED_BODY, cx),
            action.into_any_element(),
            cx,
        )
    }

    pub(super) fn render_failed(&self, reason_key: &'static str, cx: &Context<Self>) -> AnyElement {
        let action = Button::new("offline-load-retry")
            .outline()
            .label(self.t(strings::RETRY, cx))
            .control(cx)
            .busy(self.refreshing)
            .disabled(self.stale)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_clicked(cx)));
        self.state_card(
            FluxIcon::CircleAlert,
            self.t(strings::LOAD_FAILED_TITLE, cx),
            self.t(reason_key, cx),
            action.into_any_element(),
            cx,
        )
    }

    /// 居中的状态卡:图标 + 标题 + 说明 + 一个操作。
    fn state_card(
        &self,
        icon: FluxIcon,
        title: SharedString,
        body: SharedString,
        action: AnyElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = active_theme(cx);
        let tokens = theme.tokens().clone();
        let ext = theme.extended().clone();
        card(cx)
            .w_full()
            .px(tokens.spacing.lg)
            .py(tokens.spacing.xl)
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    .gap(tokens.spacing.sm)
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
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.colors.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .text_center()
                            .text_size(tokens.typography.xs.size)
                            .line_height(tokens.typography.xs.line_height)
                            .text_color(tokens.colors.muted_foreground)
                            .child(body),
                    )
                    .child(div().pt(tokens.spacing.xs).child(action)),
            )
            .into_any_element()
    }
}
