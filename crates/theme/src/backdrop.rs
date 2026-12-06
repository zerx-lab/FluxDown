//! 窗口背景：窗口不透明度、系统模糊与背景图片（设备本地偏好，不进同步目录）。
//!
//! 不透明度为 100% 时一切与未引入本功能时相同：窗口不透明，各层底色取主题原值。不透明度
//! `o`（0.1 ~ 1）小于 1 时，所有应用窗口变为半透明，层 `L` 的底色不透明度 =
//! `o + w_L × o × (1 − o)`，`w_L` 为主题 `translucency.<L>`（0 ~ 1，层次权重：中段不透明度时
//! 该层比窗口不透明度多保留的比例，0 = 与窗口不透明度相同）；两端（`o` = 1 或趋近 0）不受影响，
//! 10% 时窗口几乎完全透明。每块区域只由一层「区域底色」着色（[`FluxThemeState::pane`]），
//! 叠在其上、原本同色的整块底色改为透明（[`FluxThemeState::nested_pane`]），避免半透明叠加
//! 后越叠越实。
//!
//! 背景图片只用于主窗口（经 [`show_backdrop_image`] 登记）：宿主解码（含预模糊）后经
//! [`set_backdrop_image`] 提供；有图时主窗口保持不透明、图片铺满窗口，各层半透明底色叠在
//! 图片上。其余窗口与无图的主窗口按偏好透明或交给系统模糊。

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use gpui::{
    App, Context, Global, Hsla, IntoElement, Render, RenderImage, Window,
    WindowBackgroundAppearance, WindowId,
};
use gpui_base::RootPlugin;
use serde_json::Value;

use crate::FluxThemeState;

/// 设备本地键：窗口不透明度百分比（10 ~ 100，100 = 不透明）。
pub const BACKDROP_OPACITY_KEY: &str = "desktop.backdrop.opacity";
/// 设备本地键：窗口半透明时是否请系统模糊窗口后方内容（有背景图的主窗口除外）。
pub const BACKDROP_BLUR_KEY: &str = "desktop.backdrop.blur";
/// 设备本地键：主窗口背景图片的本机绝对路径。
pub const BACKDROP_IMAGE_KEY: &str = "desktop.backdrop.image";
/// 设备本地键：背景图片的模糊半径（px，按 1920px 宽度计）。
pub const BACKDROP_IMAGE_BLUR_KEY: &str = "desktop.backdrop.image_blur";

/// 最低窗口不透明度（百分比）：再低界面就无法辨认。
pub const BACKDROP_OPACITY_MIN: u8 = 10;
/// 不透明度选择器提供的档位（百分比，从不透明到最透明）。
pub const BACKDROP_OPACITY_STEPS: [u8; 10] = [100, 90, 80, 70, 60, 50, 40, 30, 20, 10];
/// 选择背景图片时若窗口仍不透明，自动采用的不透明度（否则图片完全被底色遮住）。
pub const BACKDROP_DEFAULT_IMAGE_OPACITY: u8 = 60;
/// 背景图片模糊半径上限（px）。
pub const BACKDROP_IMAGE_BLUR_MAX: u8 = 64;

/// 窗口背景偏好。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackdropPreferences {
    /// [`BACKDROP_OPACITY_MIN`] ~ 100。
    pub opacity: u8,
    /// 半透明时请系统模糊窗口后方内容（效果取决于平台）。
    pub blur: bool,
    /// 背景图片路径；空串视为未设置。
    pub image: Option<String>,
    /// 0 ~ [`BACKDROP_IMAGE_BLUR_MAX`]。
    pub image_blur: u8,
}

impl Default for BackdropPreferences {
    fn default() -> Self {
        Self {
            opacity: 100,
            blur: false,
            image: None,
            image_blur: 0,
        }
    }
}

impl BackdropPreferences {
    /// 从偏好快照解析；缺失或非法的键回退到默认值（不透明、无图）。
    #[must_use]
    pub fn from_values(values: &BTreeMap<String, Value>) -> Self {
        Self {
            opacity: values
                .get(BACKDROP_OPACITY_KEY)
                .and_then(|value| parse_percent(value, 100))
                .filter(|opacity| *opacity >= BACKDROP_OPACITY_MIN)
                .unwrap_or(100),
            blur: values
                .get(BACKDROP_BLUR_KEY)
                .and_then(Value::as_bool)
                .unwrap_or(false),
            image: values
                .get(BACKDROP_IMAGE_KEY)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_owned),
            image_blur: values
                .get(BACKDROP_IMAGE_BLUR_KEY)
                .and_then(|value| parse_percent(value, BACKDROP_IMAGE_BLUR_MAX))
                .unwrap_or(0),
        }
    }

    /// 窗口是否半透明（不透明度低于 100%）。
    #[must_use]
    pub fn is_translucent(&self) -> bool {
        self.opacity < 100
    }

    /// 需要宿主加载的背景图片：仅在窗口半透明时（不透明时图片会被底色完全遮住）。
    #[must_use]
    pub fn wanted_image(&self) -> Option<&str> {
        self.image.as_deref().filter(|_| self.is_translucent())
    }

    /// 层次权重为 `weight` 的层在当前窗口不透明度下的不透明度系数：
    /// `o + w × o × (1 − o)`，不透明时恒为 1。
    #[must_use]
    pub fn pane_alpha(&self, weight: f32) -> f32 {
        let opacity = f32::from(self.opacity.clamp(BACKDROP_OPACITY_MIN, 100)) / 100.;
        opacity + weight.clamp(0., 1.) * opacity * (1. - opacity)
    }

    /// 窗口应采用的系统背景外观；`has_image` = 该窗口铺有已加载的背景图片。
    #[must_use]
    pub fn window_appearance(&self, has_image: bool) -> WindowBackgroundAppearance {
        if !self.is_translucent() || has_image {
            WindowBackgroundAppearance::Opaque
        } else if self.blur {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Transparent
        }
    }
}

/// 接受整数（或其字符串形式），超出 `0..=max` 视为未设置。
fn parse_percent(value: &Value, max: u8) -> Option<u8> {
    let number = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    let number = number.round();
    (number.is_finite() && (0. ..=f64::from(max)).contains(&number)).then_some(number as u8)
}

/// 窗口的底色分层。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    /// 窗口底色 `colors.background`。
    Background,
    /// 标题栏 / 活动栏 / 状态栏 / 侧栏 `colors.chrome`。
    Chrome,
    /// 内容面 `colors.surface`。
    Surface,
}

impl FluxThemeState {
    /// 窗口背景偏好。
    pub fn backdrop(&self) -> &BackdropPreferences {
        &self.backdrop
    }

    /// 窗口是否处于半透明模式。
    pub fn is_translucent(&self) -> bool {
        self.backdrop.is_translucent()
    }

    fn pane_color_and_weight(&self, pane: Pane) -> (Hsla, f32) {
        let theme = self.resolved();
        let weights = theme.translucency;
        match pane {
            Pane::Background => (theme.base.colors.background, weights.background),
            Pane::Chrome => (theme.extended.colors.chrome, weights.chrome),
            Pane::Surface => (theme.base.colors.surface, weights.surface),
        }
    }

    /// 区域底色：窗口中一块区域（标题栏、侧栏、内容面……）唯一的整块底色。不透明时即主题原色。
    pub fn pane(&self, pane: Pane) -> Hsla {
        let (color, weight) = self.pane_color_and_weight(pane);
        if self.is_translucent() {
            color.opacity(self.backdrop.pane_alpha(weight))
        } else {
            color
        }
    }

    /// 叠在同色区域底色之上的整块底色（嵌套面板、行底遮罩等）：不透明时为主题原色，透明时
    /// 完全透明，只由下方的区域底色着色一次。
    pub fn nested_pane(&self, pane: Pane) -> Hsla {
        if self.is_translucent() {
            gpui::transparent_black()
        } else {
            self.pane_color_and_weight(pane).0
        }
    }

    /// 用于遮住下方文字的局部底色（悬停操作条、选择条、删除动画遮罩）：不透明时原样；透明时
    /// 按内容面不透明度减淡，与下方内容面叠加后仍基本遮住文字。
    pub fn mask(&self, color: Hsla) -> Hsla {
        if self.is_translucent() {
            color.opacity(
                self.backdrop
                    .pane_alpha(self.resolved().translucency.surface),
            )
        } else {
            color
        }
    }

    /// 浮在区域底色之上的元素底色（卡片、输入框、下拉框、默认按钮）：不透明时原样；半透明时
    /// 取窗口不透明度，叠在区域底色上仍略实一档，保持元素轮廓。
    pub fn raised(&self, color: Hsla) -> Hsla {
        if self.is_translucent() {
            color.opacity(f32::from(self.backdrop.opacity) / 100.)
        } else {
            color
        }
    }
}

/// 半透明窗口里背景的亮度估计：无法得知桌面 / 背景图的实际内容，按系统明暗外观取近黑或近白。
fn backdrop_estimate(dark: bool) -> Hsla {
    gpui::hsla(0., 0., if dark { 0.08 } else { 0.95 }, 1.)
}

/// 把 `color`（取其不透明色）以 `alpha` 叠在 `under` 上的合成色。
fn composite(color: Hsla, alpha: f32, under: Hsla) -> Hsla {
    let top = color.to_rgb();
    let bottom = under.to_rgb();
    let mix = |a: f32, b: f32| a * alpha + b * (1. - alpha);
    Hsla::from(gpui::Rgba {
        r: mix(top.r, bottom.r),
        g: mix(top.g, bottom.g),
        b: mix(top.b, bottom.b),
        a: 1.,
    })
}

/// 正文类文字的最低对比度（WCAG AA）。
const TEXT_MIN_CONTRAST: f32 = 4.5;
/// 次级 / 三级文字的最低对比度。
const MUTED_MIN_CONTRAST: f32 = 3.;

/// 半透明时按「有效底色」修正主题：文字色沿亮度推到与内容面、chrome 的合成底色都达标
/// （保持色相），选中 / 悬停 / 强调浅底按窗口不透明度减淡。区域底色（`background` /
/// `surface` / `chrome`）不动，由 [`FluxThemeState::pane`] 按层权重处理。不透明时不做任何事。
///
/// `dark_backdrop` = 系统处于深色外观（窗口背后多半是深色内容）。
pub(crate) fn adapt_for_backdrop(
    theme: &mut crate::ResolvedTheme,
    backdrop: &BackdropPreferences,
    dark_backdrop: bool,
) {
    if !backdrop.is_translucent() {
        return;
    }
    let under = backdrop_estimate(dark_backdrop);
    let weights = theme.translucency;
    let grounds = [
        composite(
            theme.base.colors.surface,
            backdrop.pane_alpha(weights.surface),
            under,
        ),
        composite(
            theme.extended.colors.chrome,
            backdrop.pane_alpha(weights.chrome),
            under,
        ),
    ];
    let fit = |color: Hsla, min: f32| {
        grounds.iter().fold(color, |color, ground| {
            crate::extended::with_min_contrast(color, *ground, min)
        })
    };
    let colors = &mut theme.base.colors;
    for text in [
        &mut colors.foreground,
        &mut colors.surface_foreground,
        &mut colors.secondary_foreground,
    ] {
        *text = fit(*text, TEXT_MIN_CONTRAST);
    }
    colors.muted_foreground = fit(colors.muted_foreground, MUTED_MIN_CONTRAST);
    let extended = &mut theme.extended.colors;
    extended.nav_selected_foreground = fit(extended.nav_selected_foreground, TEXT_MIN_CONTRAST);
    extended.accent_text = fit(extended.accent_text, TEXT_MIN_CONTRAST);
    extended.text_tertiary = fit(extended.text_tertiary, MUTED_MIN_CONTRAST);

    let opacity = f32::from(backdrop.opacity) / 100.;
    let colors = &mut theme.base.colors;
    for fill in [&mut colors.accent, &mut colors.muted, &mut colors.secondary] {
        *fill = fill.opacity(opacity);
    }
    let extended = &mut theme.extended.colors;
    for fill in [
        &mut extended.row_hover,
        &mut extended.nav_hover,
        &mut extended.nav_selected,
    ] {
        *fill = fill.opacity(opacity);
    }
}

/// 宿主解码好的背景图片（BGRA，已按偏好预模糊）。
#[derive(Default)]
struct BackdropImage(Option<Arc<RenderImage>>);

impl Global for BackdropImage {}

/// 当前背景图片；未设置、加载中或加载失败时为 `None`。
#[must_use]
pub fn backdrop_image(cx: &App) -> Option<Arc<RenderImage>> {
    cx.try_global::<BackdropImage>()
        .and_then(|image| image.0.clone())
}

/// 替换背景图片：旧图从各窗口的纹理图集中释放，并刷新所有窗口。
pub fn set_backdrop_image(image: Option<Arc<RenderImage>>, cx: &mut App) {
    let previous = std::mem::replace(&mut cx.default_global::<BackdropImage>().0, image);
    if let Some(previous) = previous {
        cx.drop_image(previous, None);
    }
    for handle in cx.windows() {
        if handle.update(cx, |_, window, _| window.refresh()).is_err() {
            // 已关闭的窗口不用刷新。
            continue;
        }
    }
}

/// 窗口背景的逐窗口登记：铺背景图片的窗口（主窗口）与恒不透明的窗口。
#[derive(Default)]
struct BackdropWindows {
    image: HashSet<WindowId>,
    opaque: HashSet<WindowId>,
}

impl Global for BackdropWindows {}

/// 声明窗口自己铺背景图片（只有主窗口）：图片已加载时该窗口保持不透明外观。
pub fn show_backdrop_image(window: &Window, cx: &mut App) {
    cx.default_global::<BackdropWindows>()
        .image
        .insert(window.window_handle().window_id());
}

/// 声明窗口不参与半透明（如没有区域底色、只承载浮层的辅助窗口）。
pub fn keep_window_opaque(window: &Window, cx: &mut App) {
    cx.default_global::<BackdropWindows>()
        .opaque
        .insert(window.window_handle().window_id());
}

fn window_registered(
    window: &Window,
    cx: &App,
    pick: fn(&BackdropWindows) -> &HashSet<WindowId>,
) -> bool {
    cx.try_global::<BackdropWindows>()
        .is_some_and(|windows| pick(windows).contains(&window.window_handle().window_id()))
}

/// 每个窗口一份：同步系统背景外观，并在半透明模式下清掉 Root 的整窗底色。
#[derive(Default)]
struct BackdropLayer {
    applied: Option<WindowBackgroundAppearance>,
}

impl Render for BackdropLayer {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl RootPlugin for BackdropLayer {
    fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window_registered(window, cx, |windows| &windows.opaque) {
            return;
        }
        let Some(state) = cx.try_global::<FluxThemeState>() else {
            return;
        };
        let has_image =
            backdrop_image(cx).is_some() && window_registered(window, cx, |windows| &windows.image);
        let appearance = state.backdrop().window_appearance(has_image);
        if self.applied != Some(appearance) {
            window.set_background_appearance(appearance);
            self.applied = Some(appearance);
        }
    }

    fn style(&self, surface: &mut gpui::Stateful<gpui::Div>, window: &mut Window, cx: &mut App) {
        use gpui::Styled as _;
        let translucent = cx
            .try_global::<FluxThemeState>()
            .is_some_and(FluxThemeState::is_translucent);
        if translucent && !window_registered(window, cx, |windows| &windows.opaque) {
            surface.style().background = Some(gpui::transparent_black().into());
        }
    }
}

pub(crate) fn register_root_plugin(cx: &mut App) {
    gpui_base::Root::register_plugin::<BackdropLayer>(cx, |_, _| BackdropLayer::default());
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gpui::WindowBackgroundAppearance;
    use serde_json::{Value, json};

    use super::{
        BACKDROP_BLUR_KEY, BACKDROP_IMAGE_BLUR_KEY, BACKDROP_IMAGE_KEY, BACKDROP_OPACITY_KEY,
        BackdropPreferences,
    };

    fn prefs(entries: &[(&str, Value)]) -> BackdropPreferences {
        let values: BTreeMap<String, Value> = entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect();
        BackdropPreferences::from_values(&values)
    }

    #[test]
    fn missing_or_invalid_values_stay_opaque() {
        assert_eq!(prefs(&[]), BackdropPreferences::default());
        let invalid = prefs(&[
            (BACKDROP_OPACITY_KEY, json!(101)),
            (BACKDROP_BLUR_KEY, json!("yes")),
            (BACKDROP_IMAGE_KEY, json!("   ")),
            (BACKDROP_IMAGE_BLUR_KEY, json!(-1)),
        ]);
        assert_eq!(invalid, BackdropPreferences::default());
        assert!(!invalid.is_translucent());
        assert_eq!(invalid.pane_alpha(0.), 1.);
        // 低于下限的不透明度视为未设置，而不是截到下限。
        assert_eq!(prefs(&[(BACKDROP_OPACITY_KEY, json!(5))]).opacity, 100);
    }

    #[test]
    fn accepts_numbers_and_numeric_strings() {
        let parsed = prefs(&[
            (BACKDROP_OPACITY_KEY, json!("40")),
            (BACKDROP_BLUR_KEY, json!(true)),
            (BACKDROP_IMAGE_KEY, json!(" C:\\壁纸 2024\\a b.png ")),
            (BACKDROP_IMAGE_BLUR_KEY, json!(12.4)),
        ]);
        assert_eq!(parsed.opacity, 40);
        assert!(parsed.blur);
        assert_eq!(parsed.image.as_deref(), Some("C:\\壁纸 2024\\a b.png"));
        assert_eq!(parsed.image_blur, 12);
    }

    #[test]
    fn pane_alpha_follows_opacity_with_layer_weight() {
        let at = |opacity| BackdropPreferences {
            opacity,
            ..BackdropPreferences::default()
        };
        assert_eq!(at(100).pane_alpha(0.55), 1.);
        // 权重 0：层不透明度等于窗口不透明度；10% 时几乎完全透明。
        assert!((at(10).pane_alpha(0.) - 0.1).abs() < 1e-6);
        assert!(at(10).pane_alpha(1.) < 0.2);
        // 中段：0.5 + 0.5 × 0.5 × 0.5。
        assert!((at(50).pane_alpha(0.5) - 0.625).abs() < 1e-6);
        // 权重越界按 0 ~ 1 截断。
        assert_eq!(at(50).pane_alpha(1.5), at(50).pane_alpha(1.));
        // 不透明度越低，层越透明。
        assert!(at(30).pane_alpha(0.55) < at(60).pane_alpha(0.55));
    }

    #[test]
    fn window_appearance_follows_opacity_image_and_blur() {
        let mut prefs = BackdropPreferences {
            opacity: 70,
            ..BackdropPreferences::default()
        };
        assert_eq!(
            prefs.window_appearance(false),
            WindowBackgroundAppearance::Transparent
        );
        prefs.blur = true;
        assert_eq!(
            prefs.window_appearance(false),
            WindowBackgroundAppearance::Blurred
        );
        // 背景图铺满窗口：窗口保持不透明。
        assert_eq!(
            prefs.window_appearance(true),
            WindowBackgroundAppearance::Opaque
        );
        prefs.opacity = 100;
        assert_eq!(
            prefs.window_appearance(false),
            WindowBackgroundAppearance::Opaque
        );
    }

    #[test]
    fn image_is_only_wanted_while_translucent() {
        let mut prefs = BackdropPreferences {
            image: Some("/tmp/a.png".to_owned()),
            ..BackdropPreferences::default()
        };
        assert_eq!(prefs.wanted_image(), None);
        prefs.opacity = 90;
        assert_eq!(prefs.wanted_image(), Some("/tmp/a.png"));
    }

    fn light_theme() -> crate::ResolvedTheme {
        let id = crate::BuiltinThemeId::DefaultLight;
        let (values, _) = crate::resolve(&crate::ThemeDocument::builtin(id), id.appearance());
        values.to_theme(1.)
    }

    fn ratio(a: gpui::Hsla, b: gpui::Hsla) -> f32 {
        let (a, b) = (
            crate::builtin::relative_luminance(a),
            crate::builtin::relative_luminance(b),
        );
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn opaque_backdrop_leaves_theme_untouched() {
        let original = light_theme();
        let mut theme = original.clone();
        super::adapt_for_backdrop(&mut theme, &BackdropPreferences::default(), true);
        assert_eq!(theme, original);
    }

    #[test]
    fn translucent_text_meets_contrast_against_effective_ground() {
        for (opacity, dark) in [(10, true), (50, true), (50, false), (90, true)] {
            let prefs = BackdropPreferences {
                opacity,
                ..BackdropPreferences::default()
            };
            let mut theme = light_theme();
            super::adapt_for_backdrop(&mut theme, &prefs, dark);
            let ground = super::composite(
                theme.base.colors.surface,
                prefs.pane_alpha(theme.translucency.surface),
                super::backdrop_estimate(dark),
            );
            let colors = theme.base.colors;
            assert!(ratio(colors.foreground, ground) >= 4.5, "{opacity} {dark}");
            assert!(
                ratio(colors.muted_foreground, ground) >= 3.,
                "{opacity} {dark}"
            );
            assert!(colors.accent.a <= f32::from(opacity) / 100. + 1e-6);
        }
    }
}
