//! 圆点画笔与位置探针：粒子、火花共用。

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Bounds, Hsla, IntoElement, Pixels, Point, SharedString, Styled as _, TransformationMatrix,
    Window, canvas, point, px, size,
};

const DOT: SharedString = SharedString::new_static("fluxdown/onboarding/dot");
const DOT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><circle cx="8" cy="8" r="8"/></svg>"#;

/// 画一颗圆点（窗口坐标，逻辑像素）。
///
/// 一颗就是一个带变换的单色图元：位置和大小都不取整到物理像素，慢慢归位时不抖。圆角矩形会被取整、
/// 还会拆成五块，几千颗同屏时又跳又慢。
pub(crate) fn paint_dot(window: &mut Window, cx: &App, x: f32, y: f32, diameter: f32, color: Hsla) {
    let scale = window.scale_factor();
    let width = diameter * scale;
    if width < 0.25 || color.a < 0.004 {
        return;
    }
    // 按取整后的点径选字模，缩小不超过一半，边缘不锯齿。
    let raster = width.ceil();
    let shrink = width / raster;
    let side = px(raster / scale);
    let transformation = TransformationMatrix {
        rotation_scale: [[shrink, 0.], [0., shrink]],
        translation: [x * scale - width / 2., y * scale - width / 2.],
    };
    if let Err(error) = window.paint_svg(
        Bounds::new(Point::default(), size(side, side)),
        DOT,
        Some(DOT_SVG),
        transformation,
        color,
        cx,
    ) {
        log::debug!("onboarding dot could not be painted: {error:#}");
    }
}

/// 某个元素最近一次布局后的外框（窗口坐标），粒子和火花据此找到落点。
///
/// 放在 `Rc<Cell>` 里而不是 entity：布局期写入不会让任何视图重建。
#[derive(Clone, Default)]
pub(crate) struct Anchor(Rc<Cell<Bounds<Pixels>>>);

impl Anchor {
    pub(crate) fn get(&self) -> Bounds<Pixels> {
        self.0.get()
    }

    /// 尚未布局时为 `None`。
    pub(crate) fn center(&self) -> Option<Point<Pixels>> {
        let bounds = self.0.get();
        (!bounds.is_empty()).then(|| bounds.center())
    }

    /// 铺满父元素的探针；父元素须是相对定位。`shift` 是入场动画此刻的位移，记录时减掉，
    /// 落点始终是静止位置。
    pub(crate) fn probe(&self, shift: Pixels) -> impl IntoElement + use<> {
        let anchor = self.0.clone();
        canvas(
            move |bounds, _, _| {
                anchor.set(Bounds::new(
                    bounds.origin - point(px(0.), shift),
                    bounds.size,
                ));
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}
