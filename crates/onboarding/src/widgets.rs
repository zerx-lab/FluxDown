//! 引导里的控件与小窗口示意：交互语义来自 gpui-base，外观只取本帧配色。

use std::{sync::Arc, time::Duration, time::Instant};

use gpui::{
    AnyElement, App, BoxShadow, ClickEvent, ElementId, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Point, RenderImage, Rgba, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, img, point, prelude::FluentBuilder as _,
    px, relative,
};
use gpui_base::{Button, Radio, Switch, Transition, transition};
use gpui_component::{h_flex, v_flex};
use image::{Frame as ImageFrame, Rgba as Pixel, RgbaImage};

use crate::{
    layout::Layout,
    motion::EASE,
    palette::{BLACK, Palette, WHITE, fade, mix},
    stage::dot::Anchor,
};

/// 选中铺色、开关滑动、色球放大的时长。
const RIPPLE: Duration = Duration::from_millis(600);
const SLIDE: Duration = Duration::from_millis(300);
const GROW: Duration = Duration::from_millis(450);
/// 选中铺色的圆足以盖住任何宽度的卡片。
const RIPPLE_RADIUS: f32 = 650.;
/// 色球直径。
pub(crate) const ORB: f32 = 58.;

/// 一帧里各处共用的量。
#[derive(Clone, Copy)]
pub(crate) struct Frame {
    pub time: Instant,
    pub palette: Palette,
    pub layout: Layout,
    /// 文字倍率（界面缩放 × 字号 × 系统文本大小）。
    pub scale: f32,
}

impl Frame {
    pub(crate) fn text(&self, size: f32) -> Pixels {
        px(size * self.scale)
    }

    pub(crate) fn since(&self, start: Instant) -> Duration {
        self.time.saturating_duration_since(start)
    }
}

pub(crate) type Pick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

fn policy(duration: Duration) -> Transition {
    Transition::new(duration).easing(EASE)
}

fn level(on: bool) -> f32 {
    if on { 1. } else { 0. }
}

fn shadow(color: Rgba, y: f32, blur: f32, spread: f32, inset: bool) -> BoxShadow {
    BoxShadow {
        color: color.into(),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(spread),
        inset,
    }
}

/// 键盘焦点环。
fn focus_ring(color: Rgba) -> Vec<BoxShadow> {
    vec![shadow(fade(color, 0.55), 0., 0., 3., false)]
}

// ───────────────────────── 按钮 ─────────────────────────

/// 面板主按钮。
pub(crate) fn primary_button(id: &'static str, label: SharedString, frame: &Frame) -> Button {
    let Palette {
        accent, on_accent, ..
    } = frame.palette;
    Button::new(id)
        .relative()
        .w_full()
        .px(px(18.))
        .py(px(14.))
        .rounded(px(13.))
        .bg(accent)
        .hover(move |style| style.bg(mix(accent, WHITE, 0.08)))
        .active(move |style| style.bg(mix(accent, BLACK, 0.08)))
        .focus_visible(move |style| style.shadow(focus_ring(accent)))
        .cursor_pointer()
        .text_color(on_accent)
        .text_size(frame.text(16.))
        .line_height(relative(1.5))
        .font_weight(FontWeight::SEMIBOLD)
        .justify_center()
        .text_center()
        .child(label)
}

/// 次要的纯文字按钮。
pub(crate) fn text_button(
    id: &'static str,
    label: SharedString,
    color: Rgba,
    hover: Rgba,
    frame: &Frame,
) -> Button {
    let accent = frame.palette.accent;
    Button::new(id)
        .px(px(8.))
        .rounded(px(8.))
        .hover(move |style| style.text_color(hover))
        .focus_visible(move |style| style.shadow(focus_ring(accent)))
        .cursor_pointer()
        .text_color(color)
        .text_size(frame.text(14.))
        .line_height(relative(1.5))
        .justify_center()
        .child(label)
}

// ───────────────────────── 单选卡片 ─────────────────────────

/// 一张单选卡片；选中色从点击处铺开。
pub(crate) struct OptionCard {
    pub id: ElementId,
    pub label: SharedString,
    pub note: Option<SharedString>,
    pub selected: bool,
    pub anchor: Anchor,
    /// 上次点中的位置（窗口坐标）；键盘选中时取卡片中心。
    pub origin: Option<Point<Pixels>>,
    pub on_pick: Option<Pick>,
}

impl OptionCard {
    pub(crate) fn render(self, frame: &Frame, window: &mut Window, cx: &mut App) -> Radio {
        let Palette {
            surface,
            text,
            muted,
            border,
            accent,
            on_accent,
            ..
        } = frame.palette;
        let spread = transition(
            (self.id.clone(), "ripple"),
            level(self.selected),
            policy(RIPPLE),
            window,
            cx,
        );
        let tint = mix(surface, accent, 0.2);
        let bounds = self.anchor.get();
        let origin = self
            .origin
            .filter(|origin| bounds.contains(origin))
            .unwrap_or_else(|| bounds.center())
            - bounds.origin;
        let radius = px(RIPPLE_RADIUS * spread);
        Radio::new(self.id)
            .checked(self.selected)
            .accessibility_label(self.label.clone())
            .when_some(self.on_pick, |card, on_pick| {
                card.on_change(move |_, event, window, cx| on_pick(event, window, cx))
            })
            .relative()
            .flex()
            .w_full()
            .items_center()
            .gap(px(14.))
            .px(px(20.))
            .py(frame.layout.option_padding)
            .rounded(px(16.))
            .bg(if spread >= 1. { tint } else { surface })
            .border_1()
            .border_color(mix(border, accent, spread))
            .cursor_pointer()
            .focus_visible(move |style| style.shadow(focus_ring(accent)))
            .text_color(text)
            .text_size(frame.text(17.))
            .line_height(relative(1.5))
            .child(self.anchor.probe(px(0.)))
            // 只有铺色在圆角裁剪里，文字不在：个别显卡上圆角裁剪会让子内容整组不可见。
            .when(spread > 0. && spread < 1., |card| {
                card.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(15.))
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .left(origin.x - radius)
                                .top(origin.y - radius)
                                .size(radius * 2.)
                                .rounded(radius)
                                .bg(tint),
                        ),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_none()
                    .size(px(20.))
                    .rounded_full()
                    .map(|dot| {
                        if self.selected {
                            dot.border_6().border_color(accent).bg(on_accent)
                        } else {
                            dot.border_2().border_color(muted)
                        }
                    }),
            )
            .child(
                div()
                    .relative()
                    .min_w_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.label),
            )
            .children(self.note.map(|note| {
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .text_color(muted)
                    .text_size(frame.text(13.))
                    .child(note)
            }))
    }
}

/// 主题色卡：底色、边框与两根示例条取该主题自己的颜色。
pub(crate) fn theme_tile(
    id: ElementId,
    label: SharedString,
    theme: &fluxdown_ui_theme::BuiltinThemeId,
    selected: bool,
    anchor: &Anchor,
    frame: &Frame,
    on_pick: Option<Pick>,
) -> Radio {
    let accent = frame.palette.accent;
    let colors = theme.colors();
    let bar = |width: f32| {
        div()
            .w_full()
            .h(px(7.))
            .mb(px(6.))
            .rounded(px(4.))
            .bg(colors.secondary)
            .child(
                div()
                    .h_full()
                    .w(relative(width))
                    .rounded(px(4.))
                    .bg(colors.primary),
            )
    };
    Radio::new(id)
        .checked(selected)
        .accessibility_label(label.clone())
        .when_some(on_pick, |tile, on_pick| {
            tile.on_change(move |_, event, window, cx| on_pick(event, window, cx))
        })
        .relative()
        .flex_1()
        .min_w_0()
        .p(px(10.))
        .rounded(px(13.))
        .border_2()
        .border_color(if selected {
            accent.into()
        } else {
            colors.border
        })
        .bg(colors.background)
        .cursor_pointer()
        .focus_visible(move |style| style.shadow(focus_ring(accent)))
        .text_color(colors.foreground)
        .text_size(frame.text(13.))
        .line_height(relative(1.5))
        .child(anchor.probe(px(0.)))
        .child(bar(0.7))
        .child(bar(0.38))
        .child(div().truncate().child(label))
}

/// 色球的颜色。
pub(crate) enum OrbFill {
    Color(Hsla),
    /// 自定义：一圈色相。
    Spectrum(Arc<RenderImage>),
}

/// 色球本体：选中放大、悬停略放大，位置不随大小变化。
pub(crate) fn orb(
    id: ElementId,
    fill: OrbFill,
    selected: bool,
    hovered: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let target = if selected {
        1.22
    } else if hovered {
        1.08
    } else {
        1.
    };
    let size = ORB * transition((id, "size"), target, policy(GROW), window, cx);
    let inset = px((ORB - size) / 2.);
    let gloss = div().absolute().inset_0().rounded_full().shadow(vec![
        shadow(fade(BLACK, 0.22), -9., 16., 0., true),
        shadow(fade(WHITE, 0.32), 7., 12., 0., true),
    ]);
    div()
        .relative()
        .flex_none()
        .size(px(ORB))
        .child(
            div()
                .absolute()
                .left(inset)
                .top(inset)
                .size(px(size))
                .map(|ball| match fill {
                    OrbFill::Color(color) => ball.child(div().size_full().rounded_full().bg(color)),
                    OrbFill::Spectrum(image) => ball.child(img(image).size_full().rounded_full()),
                })
                .child(gloss),
        )
        .into_any_element()
}

/// 一圈色相的贴图（自定义色球）。
pub(crate) fn spectrum() -> Arc<RenderImage> {
    const SIDE: u32 = 160;
    const STOPS: [[f32; 3]; 6] = [
        [244., 63., 94.],
        [234., 179., 8.],
        [34., 197., 94.],
        [6., 182., 212.],
        [139., 92., 246.],
        [244., 63., 94.],
    ];
    let center = SIDE as f32 / 2.;
    let pixels = RgbaImage::from_fn(SIDE, SIDE, |x, y| {
        let (dx, dy) = (x as f32 + 0.5 - center, y as f32 + 0.5 - center);
        // 自 12 点钟方向顺时针。
        let turn = (dx.atan2(-dy) / std::f32::consts::TAU).rem_euclid(1.);
        let at = turn * (STOPS.len() - 1) as f32;
        let index = (at as usize).min(STOPS.len() - 2);
        let channel = |channel: usize| {
            let (from, to) = (STOPS[index][channel], STOPS[index + 1][channel]);
            (from + (to - from) * (at - index as f32)).round() as u8
        };
        // GPUI 的位图是 BGRA。
        Pixel([channel(2), channel(1), channel(0), 255])
    });
    Arc::new(RenderImage::new(vec![ImageFrame::new(pixels)]))
}

// ───────────────────────── 开关 ─────────────────────────

/// 整行可点的开关：标题、说明与右侧滑块。
pub(crate) struct SwitchRow {
    pub id: ElementId,
    pub title: SharedString,
    pub description: SharedString,
    pub checked: bool,
    /// 滑块的外框。
    pub anchor: Anchor,
    pub on_change: Option<Pick>,
}

impl SwitchRow {
    pub(crate) fn render(self, frame: &Frame, window: &mut Window, cx: &mut App) -> Switch {
        let Palette {
            surface,
            raised,
            text,
            muted,
            border,
            accent,
            ..
        } = frame.palette;
        let slide = transition(
            (self.id.clone(), "slide"),
            level(self.checked),
            policy(SLIDE),
            window,
            cx,
        );
        Switch::new(self.id)
            .checked(self.checked)
            .accessibility_label(self.title.clone())
            .when_some(self.on_change, |row, on_change| {
                row.on_change(move |_, event, window, cx| on_change(event, window, cx))
            })
            .flex()
            .w_full()
            .items_center()
            .gap(px(18.))
            .px(px(20.))
            .py(px(16.))
            .rounded(px(16.))
            .bg(surface)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .focus_visible(move |style| style.shadow(focus_ring(accent)))
            .text_color(text)
            .line_height(relative(1.5))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(frame.text(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title),
                    )
                    .child(
                        div()
                            .text_size(frame.text(13.))
                            .text_color(muted)
                            .child(self.description),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(46.))
                    .h(px(27.))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(mix(border, accent, slide))
                    .bg(mix(raised, accent, slide))
                    .child(self.anchor.probe(px(0.)))
                    .child(
                        div()
                            .absolute()
                            .top(px(3.))
                            .left(px(3. + 19. * slide))
                            .size(px(19.))
                            .rounded_full()
                            .bg(WHITE)
                            .shadow(vec![shadow(fade(BLACK, 0.4), 1., 3., 0., false)]),
                    ),
            )
    }
}

// ───────────────────────── 小窗口示意 ─────────────────────────

/// 小窗口外框；`tilt` 是指针带来的视差（-1..=1），窗口与投影反向轻移。
pub(crate) fn mini_window(
    bar: impl IntoElement,
    body: impl IntoElement,
    tilt: (f32, f32),
    frame: &Frame,
) -> gpui::Div {
    let Palette {
        background,
        surface,
        text,
        muted,
        border,
        ..
    } = frame.palette;
    let (x, y) = tilt;
    let dot = || div().flex_none().size(px(9.)).rounded_full().bg(border);
    v_flex()
        .relative()
        .left(px(x * 5.))
        .top(px(y * 5.))
        .w_full()
        .rounded(px(13.))
        .bg(background)
        .border_1()
        .border_color(border)
        .shadow(vec![BoxShadow {
            offset: point(px(-x * 14.), px(18. - y * 10.)),
            ..shadow(fade(BLACK, 0.3), 0., 50., 0., false)
        }])
        .text_color(text)
        .text_size(frame.text(12.))
        .line_height(relative(1.5))
        .child(
            h_flex()
                .h(px(30.).max(frame.text(26.)))
                .flex_none()
                .gap(px(6.))
                .px(px(11.))
                .rounded_t(px(12.))
                .bg(surface)
                .text_color(muted)
                .child(dot())
                .child(dot())
                .child(dot())
                .child(bar),
        )
        .child(body)
}

/// 小窗口右上角的「新建下载」。
pub(crate) fn mini_button(label: SharedString, frame: &Frame) -> impl IntoElement + use<> {
    let Palette {
        accent, on_accent, ..
    } = frame.palette;
    div()
        .ml_auto()
        .flex_none()
        .px(px(9.))
        .py(px(2.))
        .rounded(px(6.))
        .bg(accent)
        .text_color(on_accent)
        .child(label)
}

/// 小窗口里的一行下载。
pub(crate) fn download_row(
    name: SharedString,
    detail: SharedString,
    progress: f32,
    frame: &Frame,
) -> impl IntoElement + use<> {
    let Palette {
        raised,
        muted,
        accent,
        ..
    } = frame.palette;
    v_flex()
        .py(px(7.))
        .gap(px(5.))
        .child(
            h_flex()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(div().flex_none().text_color(muted).child(detail)),
        )
        .child(
            div()
                .h(px(5.))
                .w_full()
                .rounded(px(3.))
                .bg(raised)
                .when(progress > 0., |track| {
                    track.child(
                        div()
                            .h_full()
                            .w(relative(progress.min(1.)))
                            .rounded(px(3.))
                            .bg(accent),
                    )
                }),
        )
}
