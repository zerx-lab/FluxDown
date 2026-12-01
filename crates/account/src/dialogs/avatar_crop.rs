//! 头像裁剪对话框：正方形视口 + 圆形遮罩，拖动平移，滚轮 / 捏合 / 滑块缩放（1–4×）。
//! 确认后把原图与取景区域交给调用方上传；取消 / 关闭什么都不发。

use std::sync::Arc;

use fluxdown_protocol::AvatarCrop;
use fluxdown_ui_components::{DialogIntent, dialog_footer, dialog_title, field_hint};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, Bounds, Canvas, Context, CursorStyle, Entity, Hsla, Image,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, ParentElement, PathBuilder, PinchEvent, Pixels, Point, Render,
    ScrollEvent, Styled, StyledImage as _, Subscription, Window, canvas, div, img, point, px,
};
use gpui_component::{
    WindowExt as _, h_flex,
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};

use crate::avatar_crop::{CropFrame, CropSource, ZOOM_MAX, ZOOM_MIN};
use crate::t;

/// 视口边长（随界面缩放）。
const VIEWPORT: f32 = 300.;
/// 对话框宽度：视口两侧留出内边距。
const DIALOG_WIDTH: f32 = 380.;
/// 滑块步长。
const ZOOM_STEP: f32 = 0.01;
/// 把「行」滚动换算成像素的行高。
const WHEEL_LINE_HEIGHT: Pixels = px(20.);
/// 每滚动 1 像素的缩放指数：一格滚轮（约 60 像素）≈ ×1.16。
const WHEEL_ZOOM_RATE: f32 = 0.0025;
/// 圆形遮罩外侧的压暗透明度。
const SCRIM_ALPHA: f32 = 0.6;
/// 圆形边线透明度。
const RIM_ALPHA: f32 = 0.9;

/// 确认回调：原图 base64、取景区域。
pub(crate) type ConfirmUpload = Box<dyn FnOnce(String, AvatarCrop, &mut Window, &mut App)>;

/// 一次拖动的起点：按下时的指针位置与图片偏移，之后按总位移求位置，贴边夹住后反向拖动能立即跟手。
#[derive(Clone, Copy)]
struct DragOrigin {
    pointer: Point<Pixels>,
    offset: (f32, f32),
}

struct AvatarCropDialog {
    translator: Entity<Translator>,
    preview: Arc<Image>,
    frame: CropFrame,
    zoom: Entity<SliderState>,
    drag: Option<DragOrigin>,
    data: String,
    on_confirm: Option<ConfirmUpload>,
    _zoom_subscription: Subscription,
}

pub(crate) fn open(
    source: CropSource,
    translator: &Entity<Translator>,
    on_confirm: ConfirmUpload,
    window: &mut Window,
    cx: &mut App,
) {
    let viewport = f32::from(active_theme(cx).text_extent(VIEWPORT));
    let frame = CropFrame::new(source.width, source.height, viewport);
    let preview = source.preview;
    let data = source.data;
    let dialog_translator = translator.clone();
    let view = cx.new(|cx| {
        let zoom = cx.new(|_| {
            SliderState::new()
                .min(ZOOM_MIN)
                .max(ZOOM_MAX)
                .step(ZOOM_STEP)
                .default_value(ZOOM_MIN)
        });
        let _zoom_subscription = cx.subscribe(
            &zoom,
            |this: &mut AvatarCropDialog, _, event: &SliderEvent, cx| {
                if let SliderEvent::Change(value) = event {
                    this.set_zoom(value.start(), cx);
                }
            },
        );
        AvatarCropDialog {
            translator: dialog_translator,
            preview: preview.clone(),
            frame,
            zoom,
            drag: None,
            data,
            on_confirm: Some(on_confirm),
            _zoom_subscription,
        }
    });
    let translator = translator.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let translator = translator.read(cx);
        let title = t(translator, "accountAvatarCropTitle");
        let cancel = t(translator, "cancel");
        let confirm = t(translator, "accountAvatarCropConfirm");
        let content = view.clone();
        let confirming = view.clone();
        let preview = preview.clone();
        dialog
            .title(dialog_title(title, cx))
            .w(active_theme(cx).text_extent(DIALOG_WIDTH))
            .content(move |body, _, _| body.child(content.clone()))
            .footer(dialog_footer(
                Some(cancel),
                confirm,
                DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, window, cx| {
                let confirmed = confirming.update(cx, |this, _| this.take_confirmation());
                if let Some((on_confirm, data, crop)) = confirmed {
                    on_confirm(data, crop, window, cx);
                }
                true
            })
            // 预览图只在本对话框内使用，关闭即从资源缓存释放。
            .on_close(move |_, _, cx| preview.clone().remove_asset(cx))
    });
}

impl AvatarCropDialog {
    /// 取走确认回调、原图与当前取景；只会成功一次，重复确认不会重复上传。
    fn take_confirmation(&mut self) -> Option<(ConfirmUpload, String, AvatarCrop)> {
        let on_confirm = self.on_confirm.take()?;
        Some((
            on_confirm,
            std::mem::take(&mut self.data),
            self.frame.crop(),
        ))
    }

    /// 滑块驱动的缩放；滑块自身已在目标位置。
    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let before = self.frame;
        self.frame.set_zoom(zoom);
        if self.frame != before {
            cx.notify();
        }
    }

    /// 滚轮 / 捏合驱动的缩放；把夹取后的结果回写滑块。
    fn zoom_by(&mut self, factor: f32, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.frame;
        self.frame.zoom_by(factor);
        if self.frame == before {
            return;
        }
        let zoom = self.frame.zoom();
        self.zoom
            .update(cx, |slider, cx| slider.set_value(zoom, window, cx));
        cx.notify();
    }

    fn scrolled(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = f32::from(event.delta.pixel_delta(WHEEL_LINE_HEIGHT).y);
        if delta == 0. {
            return;
        }
        cx.stop_propagation();
        self.zoom_by((delta * WHEEL_ZOOM_RATE).exp(), window, cx);
    }

    fn pinched(&mut self, event: &PinchEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.zoom_by(1. + event.delta, window, cx);
    }

    fn begin_drag(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.drag = Some(DragOrigin {
            pointer: event.position,
            offset: self.frame.offset(),
        });
        cx.notify();
    }

    fn drag_to(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(origin) = self.drag else {
            return;
        };
        if !event.dragging() {
            // 松开发生在窗口外：收不到 mouse up，按下状态以移动事件为准。
            self.drag = None;
            cx.notify();
            return;
        }
        let before = self.frame;
        self.frame.pan_to(
            origin.offset.0 + f32::from(event.position.x - origin.pointer.x),
            origin.offset.1 + f32::from(event.position.y - origin.pointer.y),
        );
        if self.frame != before {
            cx.notify();
        }
    }

    fn end_drag(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
    }

    fn viewport(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (shown_width, shown_height) = self.frame.display_size();
        let (offset_x, offset_y) = self.frame.offset();
        let cursor = if self.drag.is_some() {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        };
        div()
            .relative()
            .flex_none()
            .size(px(self.frame.viewport()))
            .overflow_hidden()
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::begin_drag))
            .on_scroll(cx.listener(Self::scrolled))
            .on_pinch(cx.listener(Self::pinched))
            .child(
                img(self.preview.clone())
                    .absolute()
                    .left(px(offset_x))
                    .top(px(offset_y))
                    .w(px(shown_width))
                    .h(px(shown_height))
                    .object_fit(ObjectFit::Fill),
            )
            .child(
                circular_mask(
                    gpui::black().opacity(SCRIM_ALPHA),
                    gpui::white().opacity(RIM_ALPHA),
                )
                .absolute()
                .inset_0(),
            )
    }

    fn zoom_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = active_theme(cx).tokens().clone();
        let label = t(self.translator.read(cx), "accountAvatarCropZoom");
        h_flex()
            .w_full()
            .items_center()
            .gap(tokens.spacing.md)
            .child(field_hint(label.clone(), cx))
            .child(
                div().flex_1().min_w_0().child(
                    Slider::new(&self.zoom)
                        .horizontal()
                        .accessibility_label(label),
                ),
            )
            .child(field_hint(format!("{:.1}×", self.frame.zoom()), cx))
    }
}

impl Render for AvatarCropDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let gap = active_theme(cx).tokens().spacing.lg;
        let hint = t(self.translator.read(cx), "accountAvatarCropHint");
        v_flex()
            .w_full()
            .items_center()
            .gap(gap)
            .on_mouse_move(cx.listener(Self::drag_to))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::end_drag))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::end_drag))
            .child(field_hint(hint, cx).w_full().text_center())
            .child(self.viewport(cx))
            .child(self.zoom_row(cx))
    }
}

/// 圆形遮罩：正方形去掉内切圆的部分压暗（奇偶填充），再描一圈细边线标出头像范围。
fn circular_mask(scrim: Hsla, rim: Hsla) -> Canvas<()> {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let mut shade = PathBuilder::fill();
            shade.add_polygon(
                &[
                    bounds.origin,
                    bounds.top_right(),
                    bounds.bottom_right(),
                    bounds.bottom_left(),
                ],
                true,
            );
            add_inscribed_circle(&mut shade, bounds);
            match shade.build() {
                Ok(path) => window.paint_path(path, scrim),
                Err(error) => log::warn!("build avatar crop scrim failed: {error}"),
            }
            let mut outline = PathBuilder::stroke(px(1.));
            add_inscribed_circle(&mut outline, bounds);
            match outline.build() {
                Ok(path) => window.paint_path(path, rim),
                Err(error) => log::warn!("build avatar crop rim failed: {error}"),
            }
        },
    )
}

/// 追加 `bounds` 的内切圆（两段半圆弧）。
fn add_inscribed_circle(builder: &mut PathBuilder, bounds: Bounds<Pixels>) {
    let radius = bounds.size.width.min(bounds.size.height) / 2.;
    let center = bounds.center();
    let left = point(center.x - radius, center.y);
    let right = point(center.x + radius, center.y);
    let radii = point(radius, radius);
    builder.move_to(left);
    builder.arc_to(radii, px(0.), false, true, right);
    builder.arc_to(radii, px(0.), false, true, left);
    builder.close();
}
