//! 粒子图形：把 SVG 轮廓按网格采样成点阵。

use gpui::{Bounds, Pixels, RenderImage, SvgRenderer};

/// SVG 画布边长。
const CANVAS: f32 = 220.;
/// 图形在屏幕上的最大边长（px）。
const MAX_SIDE: f32 = 330.;
/// 图形边长约铺这么多颗；点距不低于 [`MIN_PITCH`]。
const DOTS_PER_SIDE: f32 = 72.;
const MIN_PITCH: f32 = 2.75;
/// 每格 3×3 采样，覆盖率低于此值（满格为 9）不放粒子。
const MIN_COVERAGE: f32 = 1.2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Glyph {
    Logo,
    Magnet,
    Folder,
    Downloads,
    Desktop,
    Drive,
    Shield,
}

impl Glyph {
    const fn svg(self) -> &'static [u8] {
        match self {
            Self::Logo => include_bytes!("../../assets/glyphs/logo.svg"),
            Self::Magnet => include_bytes!("../../assets/glyphs/magnet.svg"),
            Self::Folder => include_bytes!("../../assets/glyphs/folder.svg"),
            Self::Downloads => include_bytes!("../../assets/glyphs/downloads.svg"),
            Self::Desktop => include_bytes!("../../assets/glyphs/desktop.svg"),
            Self::Drive => include_bytes!("../../assets/glyphs/drive.svg"),
            Self::Shield => include_bytes!("../../assets/glyphs/shield.svg"),
        }
    }

    /// 栅格化成覆盖率蒙版；素材随包内置，失败只记日志（该步不显示图形）。
    pub(crate) fn mask(self, renderer: &SvgRenderer) -> Option<Mask> {
        match renderer.render_single_frame(self.svg(), 1.) {
            Ok(image) => Mask::from_image(&image),
            Err(error) => {
                log::warn!("onboarding glyph {self:?} could not be rasterized: {error}");
                None
            }
        }
    }
}

/// 粒子的落点：中心坐标（px）与相对点径的大小（0..=1）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Slot {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
}

/// 正方形覆盖率蒙版（只留透明度）。
pub(crate) struct Mask {
    side: usize,
    alpha: Vec<u8>,
}

impl Mask {
    fn from_image(image: &RenderImage) -> Option<Self> {
        let side = usize::try_from(image.size(0).width.0).ok()?;
        let alpha: Vec<u8> = image
            .as_bytes(0)?
            .iter()
            .skip(3)
            .step_by(4)
            .copied()
            .collect();
        (side > 0 && alpha.len() == side * side).then_some(Self { side, alpha })
    }

    /// 画布坐标处的覆盖率（0..=1）。
    fn sample(&self, x: f32, y: f32) -> f32 {
        let index = |value: f32| {
            ((value / CANVAS * self.side as f32) as usize).min(self.side.saturating_sub(1))
        };
        self.alpha
            .get(index(y) * self.side + index(x))
            .map_or(0., |alpha| f32::from(*alpha) / 255.)
    }

    /// 把图形铺在 `area` 正中，返回落点与点距。
    ///
    /// 点距与起点取整到物理像素，避免摩尔纹；边缘的点按覆盖率缩小，轮廓因此平滑。
    pub(crate) fn slots(&self, area: Bounds<Pixels>, scale_factor: f32) -> (Vec<Slot>, f32) {
        let snap = |value: f32| (value * scale_factor).round() / scale_factor;
        let side = f32::from(area.size.width)
            .min(f32::from(area.size.height))
            .min(MAX_SIDE);
        let pitch = ((side / DOTS_PER_SIDE).max(MIN_PITCH) * scale_factor).ceil() / scale_factor;
        let cell = pitch * CANVAS / side;
        let grid = (CANVAS / cell).ceil() as usize;
        let center = area.center();
        let left = snap(f32::from(center.x) - pitch * grid as f32 / 2.);
        let top = snap(f32::from(center.y) - pitch * grid as f32 / 2.);
        let mut slots = Vec::new();
        for row in 0..grid {
            for column in 0..grid {
                let mut coverage = 0.;
                for v in 0..3 {
                    for u in 0..3 {
                        let at = |index: usize, part: usize| {
                            (index as f32 + (part as f32 + 0.5) / 3.) * cell
                        };
                        coverage += self.sample(at(column, u), at(row, v));
                    }
                }
                if coverage > MIN_COVERAGE {
                    slots.push(Slot {
                        x: left + (column as f32 + 0.5) * pitch,
                        y: top + (row as f32 + 0.5) * pitch,
                        scale: (coverage / 9.).sqrt(),
                    });
                }
            }
        }
        (slots, pitch)
    }
}

/// 沿一组矩形的边框均匀取 `count` 个落点。
pub(crate) fn outline(regions: &[Bounds<Pixels>], count: usize) -> Vec<Slot> {
    let half = |bounds: &Bounds<Pixels>| {
        f32::from(bounds.size.width).max(0.) + f32::from(bounds.size.height).max(0.)
    };
    let total: f32 = regions.iter().map(half).sum();
    if total <= 0. {
        return Vec::new();
    }
    let mut slots = Vec::with_capacity(count + regions.len());
    for bounds in regions {
        let share = (count as f32 * half(bounds) / total).ceil() as usize;
        slots.extend((0..share).map(|index| perimeter(bounds, index as f32 / share as f32)));
    }
    slots
}

/// 矩形边框上位置 `t`（0..1，自左上角顺时针）的落点。
fn perimeter(bounds: &Bounds<Pixels>, t: f32) -> Slot {
    let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let (left, top) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let along = t * 2. * (width + height);
    let (x, y) = if along < width {
        (left + along, top)
    } else if along < width + height {
        (left + width, top + along - width)
    } else if along < 2. * width + height {
        (left + 2. * width + height - along, top + height)
    } else {
        (left, top + 2. * (width + height) - along)
    };
    Slot { x, y, scale: 1. }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestApp, point, px, size};

    fn area(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    #[test]
    fn every_glyph_fills_its_area_without_leaving_it() {
        let mut app = TestApp::new();
        let renderer = app.update(|cx| cx.svg_renderer());
        let area = area(100., 50., 500., 300.);
        for glyph in [
            Glyph::Logo,
            Glyph::Magnet,
            Glyph::Folder,
            Glyph::Downloads,
            Glyph::Desktop,
            Glyph::Drive,
            Glyph::Shield,
        ] {
            let mask = glyph.mask(&renderer).expect("bundled glyph rasterizes");
            let (slots, pitch) = mask.slots(area, 2.);
            assert!(slots.len() > 400, "{glyph:?} has {} dots", slots.len());
            assert!(slots.len() <= super::super::field::CAPACITY, "{glyph:?}");
            assert!(
                slots.iter().all(|slot| {
                    slot.x >= 200. - pitch
                        && slot.x <= 500. + pitch
                        && slot.y >= 50. - pitch
                        && slot.y <= 350. + pitch
                        && slot.scale > 0.
                        && slot.scale <= 1.
                }),
                "{glyph:?} leaves its area"
            );
        }
    }

    #[test]
    fn cut_outs_stay_empty() {
        let mut app = TestApp::new();
        let renderer = app.update(|cx| cx.svg_renderer());
        let mask = Glyph::Shield.mask(&renderer).expect("bundled glyph");
        assert!(mask.sample(101., 134.) < 0.1, "check mark is cut out");
        assert!(mask.sample(60., 60.) > 0.9, "shield body is filled");
    }

    #[test]
    fn outline_walks_each_border_by_its_length() {
        let regions = [area(0., 0., 300., 100.), area(0., 100., 100., 100.)];
        let slots = outline(&regions, 600);
        let on_border = |slot: &Slot, bounds: &Bounds<Pixels>| {
            let near = |a: f32, b: Pixels| (a - f32::from(b)).abs() < 1e-2;
            near(slot.x, bounds.left())
                || near(slot.x, bounds.right())
                || near(slot.y, bounds.top())
                || near(slot.y, bounds.bottom())
        };
        assert_eq!(slots.len(), 600);
        assert!(slots[..400].iter().all(|slot| on_border(slot, &regions[0])));
        assert!(slots[400..].iter().all(|slot| on_border(slot, &regions[1])));
        assert!(outline(&[], 600).is_empty());
    }
}
