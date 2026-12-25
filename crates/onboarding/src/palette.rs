//! 引导界面的配色：直接取当前主题的 token（选什么就看到什么），换主题时整组平滑过渡。

use std::time::Instant;

use fluxdown_ui_theme::active_theme;
use gpui::{App, Rgba};

use crate::motion::{lerp, progress};

/// 换主题 / 主题色时配色过渡的毫秒数。
const FADE: u64 = 550;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Palette {
    pub background: Rgba,
    pub surface: Rgba,
    /// 比 `surface` 再高一层：进度槽、开关底。
    pub raised: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub border: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
}

impl Palette {
    pub(crate) fn active(cx: &App) -> Self {
        let colors = &active_theme(cx).tokens().colors;
        Self {
            background: colors.background.into(),
            surface: colors.surface.into(),
            raised: colors.secondary.into(),
            text: colors.foreground.into(),
            muted: colors.muted_foreground.into(),
            border: colors.border.into(),
            accent: colors.primary.into(),
            on_accent: colors.primary_foreground.into(),
        }
    }

    pub(crate) fn is_light(&self) -> bool {
        luminance(self.background) > 0.4
    }

    fn blend(self, to: Self, t: f32) -> Self {
        Self {
            background: mix(self.background, to.background, t),
            surface: mix(self.surface, to.surface, t),
            raised: mix(self.raised, to.raised, t),
            text: mix(self.text, to.text, t),
            muted: mix(self.muted, to.muted, t),
            border: mix(self.border, to.border, t),
            accent: mix(self.accent, to.accent, t),
            // 黑白之间的中间灰压在主题色上看不清（拖动取色时会一直停在中途），直接换。
            on_accent: to.on_accent,
        }
    }
}

/// 正在显示的配色：从上一组过渡到 `target`。
pub(crate) struct PaletteFade {
    from: Palette,
    target: Palette,
    since: Option<Instant>,
}

impl PaletteFade {
    pub(crate) fn new(palette: Palette) -> Self {
        Self {
            from: palette,
            target: palette,
            since: None,
        }
    }

    /// 换到新配色；从当前显示的颜色出发，中途再换不跳变。
    pub(crate) fn retarget(&mut self, target: Palette, now: Instant, reduce_motion: bool) {
        if target == self.target {
            return;
        }
        self.from = self.at(now);
        self.target = target;
        self.since = (!reduce_motion).then_some(now);
    }

    pub(crate) fn at(&self, now: Instant) -> Palette {
        match self.since {
            Some(since) => self.from.blend(self.target, self.level(since, now)),
            None => self.target,
        }
    }

    pub(crate) fn is_fading(&self, now: Instant) -> bool {
        self.since.is_some_and(|since| self.level(since, now) < 1.)
    }

    fn level(&self, since: Instant, now: Instant) -> f32 {
        progress(now.saturating_duration_since(since), 0, FADE)
    }
}

pub(crate) const WHITE: Rgba = gray(1.);
pub(crate) const BLACK: Rgba = gray(0.);

const fn gray(level: f32) -> Rgba {
    Rgba {
        r: level,
        g: level,
        b: level,
        a: 1.,
    }
}

/// 在 RGB 空间插值（HSL 色相插值会绕色环串色）。
pub(crate) fn mix(from: Rgba, to: Rgba, t: f32) -> Rgba {
    Rgba {
        r: lerp(from.r, to.r, t),
        g: lerp(from.g, to.g, t),
        b: lerp(from.b, to.b, t),
        a: lerp(from.a, to.a, t),
    }
}

pub(crate) fn fade(color: Rgba, alpha: f32) -> Rgba {
    Rgba {
        a: color.a * alpha.clamp(0., 1.),
        ..color
    }
}

/// WCAG 相对亮度。
fn luminance(color: Rgba) -> f32 {
    let linear = |channel: f32| {
        if channel <= 0.039_28 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

/// 绕灰轴旋转色相：给火花配邻近色。
pub(crate) fn rotate_hue(color: Rgba, degrees: f32) -> Rgba {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let gray = (1. - cos) / 3.;
    let swing = (1f32 / 3.).sqrt() * sin;
    let turn = |a: f32, b: f32, c: f32| {
        (a * (cos + gray) + b * (gray - swing) + c * (gray + swing)).clamp(0., 1.)
    };
    Rgba {
        r: turn(color.r, color.g, color.b),
        g: turn(color.g, color.b, color.r),
        b: turn(color.b, color.r, color.g),
        a: color.a,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use gpui::rgb;

    fn palette(background: u32) -> Palette {
        let color = rgb(background);
        Palette {
            background: color,
            surface: color,
            raised: color,
            text: color,
            muted: color,
            border: color,
            accent: color,
            on_accent: color,
        }
    }

    #[test]
    fn retargeting_mid_fade_continues_from_the_visible_color() {
        let start = Instant::now();
        let half = start + Duration::from_millis(FADE / 2);
        let mut fade = PaletteFade::new(palette(0x000000));
        fade.retarget(palette(0xFFFFFF), start, false);
        let visible = fade.at(half);
        fade.retarget(palette(0x000000), half, false);
        assert_eq!(fade.at(half).background, visible.background);
        assert!(fade.is_fading(half));
        assert!(!fade.is_fading(half + Duration::from_millis(FADE)));
    }

    #[test]
    fn button_text_never_passes_through_gray() {
        let start = Instant::now();
        let mut fade = PaletteFade::new(palette(0xFFFFFF));
        fade.retarget(palette(0x000000), start, false);
        assert_eq!(fade.at(start).on_accent, BLACK);
    }

    #[test]
    fn reduced_motion_switches_at_once() {
        let start = Instant::now();
        let mut fade = PaletteFade::new(palette(0x000000));
        fade.retarget(palette(0xFFFFFF), start, true);
        assert_eq!(fade.at(start), palette(0xFFFFFF));
        assert!(!fade.is_fading(start));
    }

    #[test]
    fn hue_rotation_keeps_gray_and_a_full_turn() {
        let blue = rgb(0x3B82F6);
        let back = rotate_hue(blue, 360.);
        assert!((back.r - blue.r).abs() < 1e-3 && (back.b - blue.b).abs() < 1e-3);
        let gray = rotate_hue(rgb(0x808080), 120.);
        assert!((gray.r - gray.g).abs() < 1e-3 && (gray.g - gray.b).abs() < 1e-3);
    }
}
