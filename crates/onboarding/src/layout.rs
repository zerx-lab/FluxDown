//! 随窗口大小变化的尺寸：宽窗口里面板浮在背景上，窄窗口里面板铺满。

use gpui::{Bounds, Edges, Pixels, Size, Window, point, px, size};

/// 顶部留给窗口按钮与拖动区的高度（与主窗口标题栏一致）。
pub(crate) const TITLE_BAR: Pixels = px(40.);
/// 窗口宽度不超过它时面板铺满。
const FILL_WIDTH: f32 = 960.;
/// 窗口高度不超过它时收紧留白。
const SHORT_HEIGHT: f32 = 700.;
/// 主题色的格数。
const ORBS: f32 = 5.;

/// 引导视图在窗口里的外框：Linux 自绘窗口装饰时四周留有投影，其余平台就是整个窗口。
pub(crate) fn view_bounds(window: &Window) -> Bounds<Pixels> {
    let inset = gpui_component::window_paddings(window);
    let viewport = window.viewport_size();
    Bounds::new(
        point(inset.left, inset.top),
        size(
            viewport.width - inset.left - inset.right,
            viewport.height - inset.top - inset.bottom,
        ),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layout {
    /// 面板外框（相对视图左上角）。
    pub panel: Bounds<Pixels>,
    pub radius: Pixels,
    /// 左侧文字栏宽度。
    pub side: Pixels,
    pub side_padding: Edges<Pixels>,
    pub stage_padding: Edges<Pixels>,
    /// 右侧示意与选项之间的间距。
    pub gap: Pixels,
    /// 选项卡片的上下留白。
    pub option_padding: Pixels,
    /// 主题色一格的宽度、格间距与整条的左右留白。
    pub orb_width: Pixels,
    pub orb_gap: Pixels,
    pub orb_padding: Pixels,
    /// 步骤标题字号，与它离顶部按钮行的距离。标题已经够大，不再随文字倍率放大，好给说明留出高度。
    pub heading: Pixels,
    pub heading_gap: Pixels,
}

impl Layout {
    pub(crate) fn new(view: Size<Pixels>) -> Self {
        let (width, height) = (f32::from(view.width), f32::from(view.height));
        let fill = width <= FILL_WIDTH;
        let short = height <= SHORT_HEIGHT;
        let panel = if fill {
            view
        } else {
            size(px((width * 0.9).min(1200.)), px((height * 0.86).min(760.)))
        };
        // 铺满时面板顶边就是窗口顶边，内容要让开窗口按钮。
        let clear = TITLE_BAR + px(8.);
        let side_padding = if fill {
            edges(px(24.), clear, px(28.))
        } else {
            edges(px(44.), px(44.), px(36.))
        };
        let block = if short { px(22.) } else { px(40.) };
        let stage_padding = if fill {
            edges(px(22.), clear, px(26.))
        } else {
            edges(px(46.), block, block)
        };
        let side = panel.width * 0.37;
        // 五格主题色排成一行：先压间距与留白，再压格宽。
        let room = f32::from(panel.width - side - stage_padding.left - stage_padding.right);
        let (orb_width, orb_padding) = match room {
            520.0.. => (74., 26.),
            430.0.. => (74., 14.),
            _ => (70., 14.),
        };
        let spare = room - ORBS * orb_width - 2. * (orb_padding + 1.);
        Self {
            panel: Bounds::new(
                point(
                    (view.width - panel.width) / 2.,
                    (view.height - panel.height) / 2.,
                ),
                panel,
            ),
            radius: if fill { px(0.) } else { px(22.) },
            side,
            side_padding,
            stage_padding,
            gap: if short { px(14.) } else { px(26.) },
            option_padding: if short { px(12.) } else { px(17.) },
            orb_width: px(orb_width),
            orb_gap: px((spare / (ORBS - 1.)).clamp(0., 24.)),
            orb_padding: px(orb_padding),
            heading: px((width * 0.033).clamp(30., 46.)),
            heading_gap: if short { px(22.) } else { px(34.) },
        }
    }
}

fn edges(inline: Pixels, top: Pixels, bottom: Pixels) -> Edges<Pixels> {
    Edges {
        top,
        bottom,
        left: inline,
        right: inline,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_window_floats_a_centered_panel() {
        let layout = Layout::new(size(px(1120.), px(760.)));
        assert_eq!(layout.panel.size.width, px(1008.));
        assert_eq!(layout.panel.center(), point(px(560.), px(380.)));
        assert!(layout.panel.top() > TITLE_BAR);
        assert_eq!(layout.radius, px(22.));
    }

    #[test]
    fn the_smallest_window_fills_and_clears_the_window_buttons() {
        let view = size(px(720.), px(520.));
        let layout = Layout::new(view);
        assert_eq!(layout.panel, Bounds::new(point(px(0.), px(0.)), view));
        assert_eq!(layout.radius, px(0.));
        assert!(layout.side_padding.top > TITLE_BAR && layout.stage_padding.top > TITLE_BAR);
    }

    #[test]
    fn the_accent_swatches_fit_every_window_width() {
        for width in 720..1600 {
            let layout = Layout::new(size(px(width as f32), px(760.)));
            let room = layout.panel.size.width
                - layout.side
                - layout.stage_padding.left
                - layout.stage_padding.right;
            let row = layout.orb_width * ORBS
                + layout.orb_gap * (ORBS - 1.)
                + (layout.orb_padding + px(1.)) * 2.;
            assert!(row <= room + px(0.01), "{width}: {row} > {room}");
        }
    }

    #[test]
    fn huge_windows_do_not_stretch_the_panel() {
        let layout = Layout::new(size(px(3840.), px(2160.)));
        assert_eq!(layout.panel.size, size(px(1200.), px(760.)));
        assert_eq!(layout.heading, px(46.));
    }
}
