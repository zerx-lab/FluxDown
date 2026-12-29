//! 设置面板：左侧标题、说明与按钮，右侧是当前步的内容；换步时左右各自滑入。

use std::time::Duration;

use fluxdown_ui_components::tabular_numbers;
use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement as _, SharedString, Styled, Window,
    div, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::{StyledExt as _, h_flex, v_flex};

use super::{OnboardingView, PAGE_LEAVE, PANEL_DISSOLVE, PANEL_UNFOLD, Phase};
use crate::{
    layout::view_bounds,
    model::Step,
    motion::{ACCELERATE, UNFOLD, progress, spring},
    palette::fade,
    stage::drape::circle,
    strings,
    widgets::{Frame, primary_button, text_button},
};

/// 标题与说明先后滑入（ms）与起始位移（px）。
const TEXT_DELAY: u64 = 60;
const TEXT_STAGGER: u64 = 45;
const TEXT_ENTER: u64 = 700;
const TEXT_TRAVEL: f32 = 120.;
/// 旧文字滑出的位移（px）。
const TEXT_LEAVE: f32 = -80.;

/// 一项内容入场的进度：`None` 表示不播放（离场的旧内容、减弱动态效果）。
pub(super) type Entered = Option<Duration>;

/// 横向滑入并淡入。
fn slide<E: Styled>(element: E, entered: Entered, order: u64, direction: f32) -> E {
    let settled = entered.map_or(1., |entered| {
        spring(progress(
            entered,
            TEXT_DELAY + order * TEXT_STAGGER,
            TEXT_ENTER,
        ))
    });
    element
        .relative()
        .left(px(TEXT_TRAVEL * direction * (1. - settled)))
        .opacity(settled.clamp(0., 1.))
}

impl OnboardingView {
    pub(super) fn render_wizard(
        &self,
        frame: &Frame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let elapsed = frame.since(self.since);
        let still = cx.reduce_motion();
        let opacity = if self.phase == Phase::Closing {
            1. - ACCELERATE.sample(progress(elapsed, 0, PANEL_DISSOLVE))
        } else {
            1.
        };
        let bounds = frame.layout.panel;
        let panel = h_flex()
            .absolute()
            .left(bounds.left())
            .top(bounds.top())
            .w(bounds.size.width)
            .h(bounds.size.height)
            .items_stretch()
            .opacity(opacity)
            .child(self.panel.probe(px(0.)))
            .child(self.render_side(frame, still, cx))
            .child(self.render_stage(frame, still, window, cx));
        let unfolded = progress(elapsed, 0, PANEL_UNFOLD);
        if self.phase != Phase::Wizard || still || unfolded >= 1. {
            return panel.into_any_element();
        }
        let reach = f32::from(bounds.size.width).hypot(f32::from(bounds.size.height));
        circle(
            self.unfold_from,
            px(reach * UNFOLD.sample(unfolded)),
            view_bounds(window),
            panel,
        )
        .into_any_element()
    }

    fn entered(&self, frame: &Frame, still: bool) -> Entered {
        (!still).then(|| frame.since(self.page_since))
    }

    fn render_side(
        &self,
        frame: &Frame,
        still: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let palette = frame.palette;
        let layout = frame.layout;
        let last = self.is_last();
        let label = if last {
            strings::ENTER_APP
        } else if self.choices.answered(self.step()) {
            strings::CONTINUE
        } else {
            strings::SKIP_STEP
        };
        let count = format!("{} / {}", self.index + 1, self.steps.len());
        let nav = h_flex()
            .flex_none()
            .h(px(28.))
            .justify_between()
            .text_size(frame.text(14.))
            .text_color(palette.muted)
            .child(div().when(self.index > 0, |slot| {
                slot.child(
                    text_button(
                        "onboarding-back",
                        self.text(strings::BACK, cx),
                        palette.accent,
                        palette.text,
                        frame,
                    )
                    // 文字左缘与标题对齐。
                    .ml(px(-8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .on_click(cx.listener(|this, _, window, cx| this.retreat(window, cx))),
                )
            }))
            .child(
                div()
                    .font_features(tabular_numbers())
                    .child(SharedString::from(count)),
            );
        let next = primary_button("onboarding-next", self.text(label, cx), frame)
            .track_focus(&self.primary_focus)
            .child(self.primary.probe(px(0.)))
            .on_click(cx.listener(|this, _, window, cx| this.advance(window, cx)));
        let skip = (!last).then(|| {
            text_button(
                "onboarding-skip",
                self.text(strings::SKIP_ALL, cx),
                palette.muted,
                palette.text,
                frame,
            )
            .py(px(8.))
            .on_click(cx.listener(|this, _, window, cx| this.finish(window, cx)))
        });
        let leaving = self.leaving.as_ref().map(|leaving| {
            let gone = ACCELERATE.sample(progress(frame.since(leaving.since), 0, PAGE_LEAVE));
            self.render_text(leaving.step, None, 0., frame, cx)
                .left(px(TEXT_LEAVE * leaving.direction * gone))
                .opacity(1. - gone)
        });
        let direction = if self.direction < 0. { -1. } else { 1. };
        let text = self.render_text(
            self.step(),
            self.entered(frame, still),
            direction,
            frame,
            cx,
        );
        // 圆角只画在底色上，内容用矩形裁剪：圆角裁剪在个别显卡上会让子内容整组不可见。
        div()
            .flex_none()
            .h_full()
            .w(layout.side)
            .rounded_l(layout.radius)
            .bg(palette.surface)
            .text_color(palette.text)
            .child(
                v_flex()
                    .size_full()
                    .overflow_hidden()
                    .paddings(layout.side_padding)
                    .child(nav)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .mt(layout.heading_gap)
                            .children(leaving)
                            .child(text),
                    )
                    .child(v_flex().flex_none().gap(px(10.)).child(next).children(skip)),
            )
    }

    fn render_text(
        &self,
        step: Step,
        entered: Entered,
        direction: f32,
        frame: &Frame,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (title, text) = match step {
            Step::Theme => (strings::THEME_TITLE, strings::THEME_TEXT),
            Step::Accent => (strings::ACCENT_TITLE, strings::ACCENT_TEXT),
            Step::Browser => (strings::BROWSER_TITLE, strings::BROWSER_TEXT),
            Step::Links => (strings::LINKS_TITLE, strings::LINKS_TEXT),
            Step::Folder => (strings::FOLDER_TITLE, strings::FOLDER_TEXT),
            Step::Privacy => (strings::PRIVACY_TITLE, strings::PRIVACY_TEXT),
            Step::Done => (strings::DONE_TITLE, strings::DONE_TEXT),
        };
        let title = div()
            .text_size(frame.layout.heading)
            .line_height(relative(1.16))
            .font_weight(FontWeight::BOLD)
            .child(self.text(title, cx));
        let text = div()
            .mt(px(20.))
            .text_size(frame.text(16.))
            .line_height(relative(1.7))
            .text_color(frame.palette.muted)
            .child(self.text(text, cx));
        v_flex()
            .absolute()
            .inset_0()
            .child(slide(title, entered, 0, direction))
            .child(slide(text, entered, 1, direction))
    }

    fn render_stage(
        &self,
        frame: &Frame,
        still: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let leaving = self.leaving.as_ref().map(|leaving| {
            let gone = ACCELERATE.sample(progress(frame.since(leaving.since), 0, PAGE_LEAVE));
            div()
                .absolute()
                .inset_0()
                .size_full()
                .opacity(1. - gone)
                .child(self.render_page(
                    leaving.step,
                    &leaving.anchors,
                    None,
                    false,
                    frame,
                    window,
                    cx,
                ))
        });
        let page = self.render_page(
            self.step(),
            &self.page,
            self.entered(frame, still),
            self.phase == Phase::Wizard,
            frame,
            window,
            cx,
        );
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .rounded_r(frame.layout.radius)
            .bg(fade(frame.palette.background, 0.46))
            .text_color(frame.palette.text)
            // 小窗口的投影不落到左侧文字栏上。
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .size_full()
                    .overflow_hidden()
                    .children(leaving)
                    .child(page),
            )
    }
}
