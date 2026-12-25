//! 开场：图标、大字与「开始」。

use std::time::Duration;

use gpui::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};
use gpui_base::Button;
use gpui_component::v_flex;

use super::{OnboardingView, Phase};
use crate::{
    layout::view_bounds,
    motion::{DECELERATE, progress, spring},
    palette::{WHITE, fade},
    stage::title,
    strings,
    widgets::Frame,
};

/// 「开始」在大字之后弹入（ms）。
const BUTTON_DELAY: u64 = 2350;
const BUTTON_ENTER: u64 = 850;
/// 点击后按钮放大淡出（ms）。
const BUTTON_LEAVE: u64 = 280;
/// 开场入场动画总时长。
pub(super) const ENTER: Duration = Duration::from_millis(BUTTON_DELAY + BUTTON_ENTER);

impl OnboardingView {
    pub(super) fn render_start(
        &self,
        frame: &Frame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let view = view_bounds(window).size;
        let height = f32::from(view.height);
        let elapsed = frame.since(self.since);
        let launching = self.phase == Phase::Launching;
        let (shift, opacity, grow) = if cx.reduce_motion() {
            (0., level(!launching), 1.)
        } else if launching {
            let gone = DECELERATE.sample(progress(elapsed, 0, BUTTON_LEAVE));
            (0., 1. - gone, 1. + 0.5 * gone)
        } else {
            let settled = spring(progress(elapsed, BUTTON_DELAY, BUTTON_ENTER));
            (26. * (1. - settled), settled.clamp(0., 1.), 1.)
        };
        let button = Button::new("onboarding-start")
            .track_focus(&self.primary_focus)
            .relative()
            .flex_none()
            .min_w(px(190. * grow))
            .px(px(30. * grow))
            .py(px(15. * grow))
            .rounded(px(14. * grow))
            .border_1()
            .border_color(fade(WHITE, 0.35))
            .bg(fade(WHITE, 0.14))
            .hover(|style| style.bg(fade(WHITE, 0.24)))
            .active(|style| style.bg(fade(WHITE, 0.3)))
            .focus_visible(|style| style.border_color(WHITE))
            .cursor_pointer()
            .justify_center()
            .text_center()
            .text_color(WHITE)
            .text_size(frame.text(17. * grow))
            .line_height(relative(1.5))
            .font_weight(FontWeight::SEMIBOLD)
            .child(self.primary.probe(px(shift)))
            .child(self.text(strings::START, cx))
            .on_click(cx.listener(|this, _, window, cx| this.launch(window, cx)));
        v_flex()
            .absolute()
            .inset_0()
            .size_full()
            .items_center()
            .justify_center()
            .child(
                div()
                    .relative()
                    .flex_none()
                    .size(px((height * 0.24).min(210.)))
                    .mb(px(height * 0.03))
                    .child(self.mark.probe(px(0.))),
            )
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .h(title::height(view))
                    .child(self.title.clone()),
            )
            .child(
                // 定高容器：按钮放大时不挤动上面的大字。
                div()
                    .relative()
                    .top(px(shift))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .mt(px(height * 0.055))
                    .h(frame.text(56.))
                    .opacity(opacity)
                    .child(button),
            )
    }
}

fn level(on: bool) -> f32 {
    if on { 1. } else { 0. }
}
