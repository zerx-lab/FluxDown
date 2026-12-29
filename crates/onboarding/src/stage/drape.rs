//! 背景「垂幕」。
//!
//! 画面由 `assets/drape/render-drape.py` 离线渲染：几何不动，每个明暗各 8 张，只差光的位置（0 号几乎
//! 无光，1..7 从高处走到低处）。运行时只叠化相邻两张，光就沿幕面移动，没有实时 3D。
//!
//! 单张解码后约 14 MB，画过的在显存里还有一份：只留光附近的几张，走过即释放，并且逐张解码。主题色
//! 不是默认蓝时在解码线程换色相。

use std::{
    collections::HashMap,
    f32::consts::PI,
    ops::RangeInclusive,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, AppContext as _, Bounds, BoxShadow, Context, Corners, Div, IntoElement,
    ParentElement as _, Pixels, Point, Render, RenderImage, Rgba, Styled as _, Subscription, Task,
    Window, canvas, div, fill, point, prelude::FluentBuilder as _, px, rgb, size,
};
use image::{Frame, ImageError, ImageFormat};

use super::dot::Anchor;
use crate::{
    layout::{Layout, view_bounds},
    motion::{frame_step, now},
    palette::{BLACK, fade},
};

/// 光的位置数。
pub(crate) const LAMPS: usize = 8;
/// 图片未就绪时的底色。
const NIGHT: u32 = 0x0B0D12;
const PAPER: u32 = 0xE6EAF1;
/// 没有操作时光只是极慢地呼吸，按此间隔重画就够。
const IDLE_FRAME: Duration = Duration::from_millis(40);
/// 点击让光向前一荡的时长（s）与保留时长（s）。
const PULSE: f32 = 1.6;
const PULSE_LIFE: f32 = 2.;
/// 光离某张还有这么远（占相邻两张的间隔）就开始解码；再远出一截才释放，来回摆动时不反复解码。
const FETCH_MARGIN: f32 = 0.25;
const KEEP_MARGIN: f32 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Tone {
    Dark,
    Light,
}

/// 画面的样子。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Look {
    pub tone: Tone,
    /// 换成这个颜色（0xRRGGBB）的色相；`None` = 保持原图的蓝。
    pub hue: Option<u32>,
    /// 盖在画面上的主题底色。
    pub wash: Option<Rgba>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FrameKey {
    tone: Tone,
    hue: Option<u32>,
    lamp: usize,
}

impl FrameKey {
    fn new(look: &Look, lamp: usize) -> Self {
        Self {
            tone: look.tone,
            hue: look.hue,
            lamp,
        }
    }
}

enum FrameSlot {
    Ready(Arc<RenderImage>),
    Failed,
}

/// 正在解码的一张；丢弃即取消。
struct Decoding {
    key: FrameKey,
    _task: Task<()>,
}

/// 新画面解码好后从一点圆形扩散开，盖住旧画面；没有起点时直接换上。
struct Reveal {
    look: Look,
    from: Option<Point<Pixels>>,
    /// 半径，占视图对角线的比例。
    radius: f32,
}

struct Pulse {
    power: f32,
    age: f32,
}

/// 设置面板的外形：投影画在面板之下，再按面板外形重铺一次背景，半透明的面板里不会透出投影。
struct Plate {
    anchor: Anchor,
    /// 投影的浓度（0..=1），面板展开后淡入、离场时淡出。
    shadow: f32,
    wait: f32,
    shown: bool,
}

impl Plate {
    fn step(&mut self, dt: f32) {
        if !self.shown {
            self.shadow = (self.shadow - dt * 2.4).max(0.);
        } else if self.wait > 0. {
            self.wait -= dt;
        } else {
            self.shadow = (self.shadow + dt * 2.).min(1.);
        }
    }

    fn is_settled(&self) -> bool {
        self.shown && self.shadow >= 1.
    }
}

pub(crate) struct DrapeView {
    look: Look,
    reveal: Option<Reveal>,
    /// 即将换上的画面，提前解码。
    upcoming: Option<Look>,
    frames: HashMap<FrameKey, FrameSlot>,
    decoding: Option<Decoding>,
    clock: f32,
    /// 指针偏离中线的程度（-0.5..=0.5）及缓动后的值。
    sway_target: f32,
    sway: f32,
    lamp_target: f32,
    lamp: f32,
    /// 光走向目标的快慢（1/s），越小越慢。
    pace: f32,
    zoom_target: f32,
    zoom: f32,
    pulses: Vec<Pulse>,
    plate: Option<Plate>,
    last: Option<Instant>,
    idle: Option<Task<()>>,
    _activation: Subscription,
}

impl DrapeView {
    pub(crate) fn new(look: Look, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            look,
            reveal: None,
            upcoming: None,
            frames: HashMap::new(),
            decoding: None,
            clock: 0.,
            sway_target: 0.,
            sway: 0.,
            lamp_target: 0.,
            lamp: 0.,
            pace: 1.6,
            zoom_target: 0.,
            zoom: 0.,
            pulses: Vec::new(),
            plate: None,
            last: None,
            idle: None,
            // 窗口不活动时停止呼吸，回到前台再继续。
            _activation: cx.observe_window_activation(window, |_, _, cx| cx.notify()),
        }
    }

    /// 换画面：给出 `from` 时从那一点扩散开，否则直接换。
    pub(crate) fn show(&mut self, look: Look, from: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        self.upcoming = None;
        let shown = self.reveal.as_ref().map_or(self.look, |reveal| reveal.look);
        if shown == look {
            return;
        }
        // 正在扩散的直接转正；还没解码好的从未露面，丢弃即可。
        if let Some(reveal) = self.reveal.take()
            && reveal.radius > 0.
        {
            self.look = reveal.look;
        }
        self.reveal = (self.look != look).then(|| Reveal {
            look,
            from: from.filter(|_| !cx.reduce_motion()),
            radius: 0.,
        });
        cx.notify();
    }

    /// 提前解码稍后要换上的画面。
    pub(crate) fn prepare(&mut self, look: Look, cx: &mut Context<Self>) {
        self.upcoming = Some(look);
        cx.notify();
    }

    /// 光走到第 `lamp` 个位置。
    pub(crate) fn light(&mut self, lamp: f32, pace: f32, cx: &mut Context<Self>) {
        self.lamp_target = lamp;
        self.pace = pace;
        cx.notify();
    }

    /// 光向前一荡再回来。
    pub(crate) fn pulse(&mut self, power: f32, cx: &mut Context<Self>) {
        if cx.reduce_motion() {
            return;
        }
        if self.pulses.len() >= 2 {
            self.pulses.remove(0);
        }
        self.pulses.push(Pulse { power, age: 0. });
        cx.notify();
    }

    /// 指针横向位置（占视图宽度，0..=1）。
    pub(crate) fn point(&mut self, across: f32, cx: &mut Context<Self>) {
        self.sway_target = across - 0.5;
        if !cx.reduce_motion() {
            cx.notify();
        }
    }

    /// 镜头推近。
    pub(crate) fn push_in(&mut self, cx: &mut Context<Self>) {
        self.zoom_target = 1.;
        cx.notify();
    }

    /// 面板出现：等它展开后投影淡入。
    pub(crate) fn raise_plate(&mut self, anchor: &Anchor, cx: &mut Context<Self>) {
        self.plate = Some(Plate {
            anchor: anchor.clone(),
            shadow: 0.,
            wait: 0.4,
            shown: true,
        });
        cx.notify();
    }

    /// 面板离场：投影淡出。
    pub(crate) fn drop_plate(&mut self, cx: &mut Context<Self>) {
        if let Some(plate) = &mut self.plate {
            plate.shown = false;
        }
        cx.notify();
    }

    /// 释放全部图片（含显存）；引导结束时调用。
    pub(crate) fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.decoding = None;
        for (_, slot) in self.frames.drain() {
            if let FrameSlot::Ready(image) = slot {
                cx.drop_image(image, Some(window));
            }
        }
    }

    fn snap(&mut self) {
        self.lamp = self.lamp_target;
        self.zoom = self.zoom_target;
        self.sway = 0.;
        self.pulses.clear();
        self.advance_reveal(None);
        self.plate = self.plate.take().filter(|plate| plate.shown);
        if let Some(plate) = &mut self.plate {
            plate.shadow = 1.;
        }
    }

    fn step(&mut self, dt: f32) {
        self.clock += dt;
        self.sway += (self.sway_target - self.sway) * (1. - (-dt * 2.4).exp());
        self.lamp += (self.lamp_target - self.lamp) * (1. - (-dt * self.pace).exp());
        self.zoom = (self.zoom + dt * 1.1).min(self.zoom_target);
        for pulse in &mut self.pulses {
            pulse.age += dt;
        }
        self.pulses.retain(|pulse| pulse.age < PULSE_LIFE);
        if let Some(plate) = &mut self.plate {
            plate.step(dt);
        }
        self.plate = self
            .plate
            .take()
            .filter(|plate| plate.shown || plate.shadow > 0.);
        self.advance_reveal(Some(dt));
    }

    /// 新画面解码好之前一直显示旧的；`dt` 为 `None` 时不播放扩散。
    fn advance_reveal(&mut self, dt: Option<f32>) {
        let at = self.position();
        let Some(mut reveal) = self.reveal.take() else {
            return;
        };
        // 已经在扩散的不因光荡到没解码的位置而停下。
        if reveal.radius > 0. || self.is_ready(&reveal.look, at) {
            match dt.filter(|_| reveal.from.is_some()) {
                Some(dt) => reveal.radius += dt * (0.5 + reveal.radius * 3.4),
                None => reveal.radius = f32::INFINITY,
            }
        }
        if reveal.radius > 1. {
            self.look = reveal.look;
        } else {
            self.reveal = Some(reveal);
        }
    }

    /// 光此刻的位置 = 当前步骤 + 极慢的呼吸 + 指针带来的偏移 + 点击时的一荡。
    fn position(&self) -> f32 {
        let kick: f32 = self
            .pulses
            .iter()
            .map(|pulse| {
                let wave = ((pulse.age / PULSE).min(1.) * PI).sin();
                pulse.power * wave * wave * 0.9
            })
            .sum();
        let awake = self.lamp.min(1.);
        let drift = (self.clock * 0.4).sin() * 0.16 - self.sway * 0.9 + kick;
        (self.lamp + drift * awake).clamp(0., (LAMPS - 1) as f32)
    }

    fn slot(&self, look: &Look, lamp: usize) -> Option<&FrameSlot> {
        self.frames.get(&FrameKey::new(look, lamp))
    }

    /// 光所在的相邻两张都已有结果。
    fn is_ready(&self, look: &Look, at: f32) -> bool {
        let lamp = lower_lamp(at);
        [lamp, lamp + 1].into_iter().all(|lamp| {
            matches!(
                self.slot(look, lamp),
                Some(FrameSlot::Ready(_) | FrameSlot::Failed)
            )
        })
    }

    /// 开始解码下一张要用的，取出已经用不到的；返回后者供释放。
    fn sync_frames(&mut self, at: f32, cx: &mut Context<Self>) -> Vec<Arc<RenderImage>> {
        // 各画面要解码的与可以留着的范围，先备要留下来的。即将离场的旧画面和还没换上的下一个只露面
        // 一瞬，只备光此刻所在的两张。
        let lasting = |look| {
            let target = self.lamp_target;
            (
                look,
                lamps(at, target, FETCH_MARGIN),
                lamps(at, target, KEEP_MARGIN),
            )
        };
        let passing = |look| (look, lamps(at, at, 0.), lamps(at, at, FETCH_MARGIN));
        let looks = [
            Some(lasting(
                self.reveal.as_ref().map_or(self.look, |reveal| reveal.look),
            )),
            self.reveal.as_ref().map(|_| passing(self.look)),
            self.upcoming.map(passing),
        ];
        let keeps = |key: &FrameKey| {
            looks.iter().flatten().any(|(look, _, keep)| {
                FrameKey::new(look, key.lamp) == *key && keep.contains(&key.lamp)
            })
        };
        let mut retired = Vec::new();
        self.frames.retain(|key, slot| {
            let keep = keeps(key);
            if !keep && let FrameSlot::Ready(image) = slot {
                retired.push(image.clone());
            }
            keep
        });
        self.decoding = self.decoding.take().filter(|decoding| keeps(&decoding.key));
        if self.decoding.is_none() {
            let next = looks.iter().flatten().find_map(|(look, fetch, _)| {
                fetch
                    .clone()
                    .map(|lamp| FrameKey::new(look, lamp))
                    .filter(|key| !self.frames.contains_key(key))
                    .min_by(|a, b| {
                        let distance = |key: &FrameKey| (key.lamp as f32 - at).abs();
                        distance(a).total_cmp(&distance(b))
                    })
            });
            self.decoding = next.map(|key| Decoding {
                key,
                _task: load(key, cx),
            });
        }
        retired
    }

    /// 离 `lamp` 最近的一张已就绪的图。
    fn nearest(&self, look: &Look, lamp: usize) -> Option<Arc<RenderImage>> {
        (0..LAMPS)
            .filter_map(|candidate| match self.slot(look, candidate) {
                Some(FrameSlot::Ready(image)) => Some((candidate.abs_diff(lamp), image)),
                _ => None,
            })
            .min_by_key(|(distance, _)| *distance)
            .map(|(_, image)| image.clone())
    }

    fn picture(&self, look: &Look, at: f32) -> Picture {
        let lamp = lower_lamp(at);
        let mix = at - lamp as f32;
        let under = self.nearest(look, lamp);
        let over = self
            .nearest(look, lamp + 1)
            .filter(|over| mix > 0.004 && under.as_ref().is_none_or(|under| under.id != over.id));
        Picture {
            base: rgb(match look.tone {
                Tone::Dark => NIGHT,
                Tone::Light => PAPER,
            }),
            under,
            over: over.map(|image| (image, mix)),
            wash: look.wash,
            zoom: 1.05 + self.zoom * self.zoom * 0.3,
            sway: self.sway,
        }
    }

    fn is_busy(&self) -> bool {
        self.reveal.is_some()
            || self.plate.as_ref().is_some_and(|plate| !plate.is_settled())
            || !self.pulses.is_empty()
            || self.zoom != self.zoom_target
            || (self.lamp_target - self.lamp).abs() > 0.01
            || (self.sway_target - self.sway).abs() > 0.002
    }
}

/// `at` 左侧的一张；最后一张留给叠化的右侧。
fn lower_lamp(at: f32) -> usize {
    (at.max(0.) as usize).min(LAMPS - 2)
}

/// 光在 `at`、正走向 `target` 时要备好的几张：两侧各留 `margin`，去向上最多多备一张。
fn lamps(at: f32, target: f32, margin: f32) -> RangeInclusive<usize> {
    let next = target.clamp(at - 1., at + 1.);
    lower_lamp(at.min(next) - margin)..=lower_lamp(at.max(next) + margin) + 1
}

fn load(key: FrameKey, cx: &mut Context<DrapeView>) -> Task<()> {
    let decoded = cx.background_spawn(async move { decode(key) });
    cx.spawn(async move |this, cx| {
        let slot = match decoded.await {
            Ok(image) => FrameSlot::Ready(Arc::new(image)),
            Err(error) => {
                log::warn!("onboarding backdrop {key:?} could not be decoded: {error}");
                FrameSlot::Failed
            }
        };
        let Ok(()) = this.update(cx, |this, cx| {
            this.frames.insert(key, slot);
            this.decoding = None;
            // 重画时接着解码下一张。
            cx.notify();
        }) else {
            // 引导已结束。
            return;
        };
    })
}

macro_rules! drape_frames {
    ($tone:literal) => {
        [
            include_bytes!(concat!("../../assets/drape/drape-", $tone, "-0.webp")),
            include_bytes!(concat!("../../assets/drape/drape-", $tone, "-1.webp")),
            include_bytes!(concat!("../../assets/drape/drape-", $tone, "-2.webp")),
            include_bytes!(concat!("../../assets/drape/drape-", $tone, "-3.webp")),
            include_bytes!(concat!("../../assets/drape/drape-", $tone, "-4.webp")),
            include_bytes!(concat!("../../assets/drape/drape-", $tone, "-5.webp")),
            include_bytes!(concat!("../../assets/drape/drape-", $tone, "-6.webp")),
            include_bytes!(concat!("../../assets/drape/drape-", $tone, "-7.webp")),
        ]
    };
}

static DARK: [&[u8]; LAMPS] = drape_frames!("dark");
static LIGHT: [&[u8]; LAMPS] = drape_frames!("light");

fn decode(key: FrameKey) -> Result<RenderImage, ImageError> {
    let frames = match key.tone {
        Tone::Dark => &DARK,
        Tone::Light => &LIGHT,
    };
    let source = frames[key.lamp.min(LAMPS - 1)];
    let mut pixels = image::load_from_memory_with_format(source, ImageFormat::WebP)?.into_rgba8();
    let tint = key.hue.map(HueShift::new);
    for pixel in pixels.pixels_mut() {
        let [red, green, blue, alpha] = pixel.0;
        let [red, green, blue] = match &tint {
            Some(tint) => tint.apply([red, green, blue]),
            None => [red, green, blue],
        };
        // GPUI 的位图是 BGRA。
        pixel.0 = [blue, green, red, alpha];
    }
    Ok(RenderImage::new(vec![Frame::new(pixels)]))
}

/// W3C 合成规范的 `hue` 混合：保留原图的饱和度与亮度，只换色相。
struct HueShift {
    /// 目标色相在满饱和时的三通道（最小 0、最大 1），及其亮度。
    direction: [f32; 3],
    luma: f32,
}

impl HueShift {
    fn new(color: u32) -> Self {
        let [_, red, green, blue] = color.to_be_bytes().map(f32::from);
        let low = red.min(green).min(blue);
        let span = red.max(green).max(blue) - low;
        let direction = if span > 0. {
            [red, green, blue].map(|channel| (channel - low) / span)
        } else {
            [0.; 3]
        };
        Self {
            direction,
            luma: luma(direction),
        }
    }

    fn apply(&self, source: [u8; 3]) -> [u8; 3] {
        let channels = source.map(f32::from);
        let [red, green, blue] = channels;
        let saturation = red.max(green).max(blue) - red.min(green).min(blue);
        let target = luma(channels);
        let shift = target - saturation * self.luma;
        let mut shifted = self.direction.map(|channel| channel * saturation + shift);
        let low = shifted[0].min(shifted[1]).min(shifted[2]);
        let high = shifted[0].max(shifted[1]).max(shifted[2]);
        // 越界时向同亮度的灰收拢，亮度不变。
        let squeeze = if low < 0. {
            target / (target - low)
        } else if high > 255. {
            (255. - target) / (high - target)
        } else {
            1.
        };
        if squeeze < 1. {
            shifted = shifted.map(|channel| target + (channel - target) * squeeze);
        }
        shifted.map(|channel| channel.round().clamp(0., 255.) as u8)
    }
}

fn luma([red, green, blue]: [f32; 3]) -> f32 {
    0.3 * red + 0.59 * green + 0.11 * blue
}

/// 一帧画面的全部输入。
#[derive(Clone)]
struct Picture {
    base: Rgba,
    under: Option<Arc<RenderImage>>,
    /// 叠在上面的下一张及其不透明度。
    over: Option<(Arc<RenderImage>, f32)>,
    wash: Option<Rgba>,
    zoom: f32,
    sway: f32,
}

impl Picture {
    /// 铺满父元素（与视图同位同大）；给出 `plate` 时只画它外框内的部分，图像位置仍按整个视图算。
    fn element(self, plate: Option<Anchor>, corners: Corners<Pixels>) -> Div {
        let Self {
            base,
            under,
            over,
            wash,
            zoom,
            sway,
        } = self;
        let area = move |view: Bounds<Pixels>| plate.as_ref().map_or(view, |plate| plate.get());
        let image = {
            let area = area.clone();
            move |image: Arc<RenderImage>| {
                let area = area.clone();
                layer(move |view, window| {
                    let placed = cover(view, &image, zoom, sway);
                    if let Err(error) =
                        window.paint_image(area(view), placed, corners, image, 0, false)
                    {
                        log::debug!("onboarding backdrop could not be painted: {error:#}");
                    }
                })
            }
        };
        let color = {
            move |color: Rgba| {
                let area = area.clone();
                layer(move |view, window| {
                    window.paint_quad(fill(area(view), color).corner_radii(corners));
                })
            }
        };
        full()
            .child(color(base))
            .children(under.map(&image))
            .children(over.map(|(over, mix)| full().opacity(mix).child(image(over))))
            .children(wash.map(color))
    }
}

/// 铺满父元素的容器。
fn full() -> Div {
    div().absolute().inset_0().size_full()
}

fn layer(paint: impl FnOnce(Bounds<Pixels>, &mut Window) + 'static) -> impl IntoElement {
    canvas(|_, _, _| (), move |view, (), window, _| paint(view, window))
        .absolute()
        .inset_0()
        .size_full()
}

/// 图像按「铺满」放进视图：略放大留出左右摆动的余量。
fn cover(view: Bounds<Pixels>, image: &RenderImage, zoom: f32, sway: f32) -> Bounds<Pixels> {
    let natural = image.size(0);
    let (natural_width, natural_height) = (
        natural.width.0.max(1) as f32,
        natural.height.0.max(1) as f32,
    );
    let (width, height) = (f32::from(view.size.width), f32::from(view.size.height));
    let scale = (width / natural_width).max(height / natural_height) * zoom;
    let placed = size(px(natural_width * scale), px(natural_height * scale));
    let slack = point(
        (view.size.width - placed.width) / 2.,
        (view.size.height - placed.height) / 2.,
    );
    Bounds::new(
        view.origin + slack - point(px(sway * width * 0.018), px(0.)),
        placed,
    )
}

/// 只露出以 `center`（窗口坐标）为心、`radius` 为半径的圆；`content` 仍按 `view` 的位置与大小布局。
pub(crate) fn circle(
    center: Point<Pixels>,
    radius: Pixels,
    view: Bounds<Pixels>,
    content: impl IntoElement,
) -> Div {
    let corner = center - point(radius, radius) - view.origin;
    div()
        .absolute()
        .left(corner.x)
        .top(corner.y)
        .size(radius * 2.)
        .rounded(radius)
        .overflow_hidden()
        .child(
            div()
                .absolute()
                .left(-corner.x)
                .top(-corner.y)
                .w(view.size.width)
                .h(view.size.height)
                .child(content),
        )
}

/// 视图对角线长。
pub(crate) fn diagonal(view: Bounds<Pixels>) -> f32 {
    f32::from(view.size.width).hypot(f32::from(view.size.height))
}

impl Render for DrapeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let time = now(cx);
        let still = cx.reduce_motion();
        if still {
            self.snap();
        } else {
            self.step(frame_step(self.last, time));
        }
        self.last = Some(time);
        let at = self.position();
        let retired = self.sync_frames(at, cx);
        if !retired.is_empty() {
            // 上一帧还在用它们，下一帧画完再释放显存。
            window.on_next_frame(move |window, cx| {
                for image in retired {
                    cx.drop_image(image, Some(window));
                }
            });
        }

        let view = view_bounds(window);
        // 面板铺满窗口时没有投影。
        let radius = Layout::new(view.size).radius;
        let plate = self.plate.as_ref().filter(|_| radius > px(0.));
        let current = self.picture(&self.look, at);
        let reveal = self.reveal.as_ref().and_then(|reveal| {
            let from = reveal.from.filter(|_| reveal.radius > 0.)?;
            Some((
                self.picture(&reveal.look, at),
                from,
                px(reveal.radius * diagonal(view)),
            ))
        });
        let pictures = |plate: Option<Anchor>, corners: Corners<Pixels>| -> Vec<AnyElement> {
            let mut elements = vec![
                current
                    .clone()
                    .element(plate.clone(), corners)
                    .into_any_element(),
            ];
            if let Some((picture, from, radius)) = &reveal {
                let picture = picture.clone().element(plate, corners);
                elements.push(circle(*from, *radius, view, picture).into_any_element());
            }
            elements
        };
        let window_corners = gpui_component::window_corner_radii(window, cx);
        let root =
            full()
                .children(pictures(None, window_corners))
                .when_some(plate, |root, plate| {
                    let corners = Corners::all(radius);
                    let shadow = {
                        let anchor = plate.anchor.clone();
                        let color = fade(BLACK, 0.4 * plate.shadow);
                        layer(move |_, window| {
                            window.paint_drop_shadows(
                                anchor.get(),
                                corners,
                                &[BoxShadow {
                                    color: color.into(),
                                    offset: point(px(0.), px(30.)),
                                    blur_radius: px(90.),
                                    spread_radius: px(0.),
                                    inset: false,
                                }],
                            );
                        })
                    };
                    root.child(shadow)
                        .children(pictures(Some(plate.anchor.clone()), corners))
                });

        if self.is_busy() {
            window.request_animation_frame();
        } else if !still && window.is_window_active() {
            self.idle = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(IDLE_FRAME).await;
                let Ok(()) = this.update(cx, |_, cx| cx.notify()) else {
                    // 引导已结束。
                    return;
                };
            }));
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestApp, TestAppWindow};

    use super::*;

    const DARK_LOOK: Look = Look {
        tone: Tone::Dark,
        hue: None,
        wash: None,
    };
    const LIGHT_LOOK: Look = Look {
        tone: Tone::Light,
        hue: None,
        wash: None,
    };

    /// 逐帧推进；返回期间同时留着的最多张数。
    fn run(app: &mut TestApp, window: &mut TestAppWindow<DrapeView>, frames: usize) -> usize {
        let mut most = 0;
        for _ in 0..frames {
            app.advance_clock(Duration::from_millis(16));
            app.run_until_parked();
            window.update(|_, window, cx| {
                window.simulate_next_frame(cx);
            });
            app.run_until_parked();
            most = most.max(window.read(|drape, _| drape.frames.len()));
        }
        most
    }

    fn open(app: &mut TestApp) -> TestAppWindow<DrapeView> {
        app.update(gpui_component::init);
        app.open_window(|window, cx| {
            let mut drape = DrapeView::new(DARK_LOOK, window, cx);
            drape.light(2., 1.6, cx);
            drape
        })
    }

    #[test]
    fn only_the_frames_around_the_light_are_fetched() {
        assert_eq!(lamps(0., 0., FETCH_MARGIN), 0..=1);
        assert_eq!(lamps(2., 2., FETCH_MARGIN), 1..=3);
        assert_eq!(lamps(7., 7., FETCH_MARGIN), 6..=7);
        // 走得再远也只多备前方一张。
        assert_eq!(lamps(1., 7., FETCH_MARGIN), 0..=3);
        assert_eq!(lamps(6., 1., FETCH_MARGIN), 4..=7);
        // 静止时的呼吸与指针摆动不会让两侧的图进进出出。
        for at in [1.4, 1.8, 2.2, 2.6] {
            assert_eq!(lamps(at, 2., FETCH_MARGIN), 1..=3, "at {at}");
        }
    }

    #[test]
    fn changing_the_look_keeps_the_old_picture_until_the_new_one_is_ready() {
        let mut app = TestApp::new();
        let mut window = open(&mut app);
        assert!(run(&mut app, &mut window, 300) <= 4);
        for from in [None, Some(point(px(10.), px(10.)))] {
            let look = window.read(|drape, _| match drape.look.tone {
                Tone::Dark => LIGHT_LOOK,
                Tone::Light => DARK_LOOK,
            });
            window.update(|drape, _, cx| {
                drape.show(look, from, cx);
                let at = drape.position();
                drape.advance_reveal(Some(0.016));
                drape.advance_reveal(None);
                assert!(drape.look != look, "nothing is decoded yet");
                assert!(drape.is_ready(&drape.look, at));
            });
            assert!(run(&mut app, &mut window, 300) <= 7);
            window.read(|drape, _| {
                assert!(drape.look == look && drape.reveal.is_none());
                assert!(drape.frames.len() <= 4);
                assert!(drape.frames.keys().all(|key| key.tone == look.tone));
            });
        }
    }

    #[test]
    fn a_look_replaced_before_it_is_decoded_never_shows() {
        let mut app = TestApp::new();
        let mut window = open(&mut app);
        run(&mut app, &mut window, 60);
        let from = Some(point(px(10.), px(10.)));
        window.update(|drape, _, cx| {
            drape.show(LIGHT_LOOK, from, cx);
            let green = Look {
                hue: Some(0x22C55E),
                ..LIGHT_LOOK
            };
            drape.show(green, from, cx);
            assert!(drape.look == DARK_LOOK);
            drape.show(DARK_LOOK, from, cx);
            assert!(drape.look == DARK_LOOK && drape.reveal.is_none());
        });
    }

    #[test]
    fn reduced_motion_swaps_the_picture_once_it_is_ready() {
        let mut app = TestApp::new();
        app.update(|cx| cx.set_reduce_motion(true));
        let mut window = open(&mut app);
        run(&mut app, &mut window, 20);
        let from = Some(point(px(10.), px(10.)));
        window.update(|drape, _, cx| drape.show(LIGHT_LOOK, from, cx));
        run(&mut app, &mut window, 20);
        window.read(|drape, _| {
            assert!(drape.look == LIGHT_LOOK && drape.reveal.is_none());
            assert!(drape.nearest(&LIGHT_LOOK, 2).is_some());
        });
    }

    #[test]
    fn releasing_drops_every_picture() {
        let mut app = TestApp::new();
        let mut window = open(&mut app);
        run(&mut app, &mut window, 60);
        let held = window.read(|drape, _| {
            drape
                .frames
                .values()
                .filter_map(|slot| match slot {
                    FrameSlot::Ready(image) => Some(Arc::downgrade(image)),
                    FrameSlot::Failed => None,
                })
                .collect::<Vec<_>>()
        });
        assert!(!held.is_empty());
        window.update(|drape, window, cx| {
            drape.release(window, cx);
            assert!(drape.frames.is_empty() && drape.decoding.is_none());
        });
        assert!(held.iter().all(|image| image.strong_count() == 0));
    }

    #[test]
    fn every_bundled_frame_decodes_at_the_same_size() {
        for tone in [Tone::Dark, Tone::Light] {
            for lamp in 0..LAMPS {
                let key = FrameKey {
                    tone,
                    hue: None,
                    lamp,
                };
                let image = decode(key).expect("bundled backdrop decodes");
                assert_eq!(
                    (image.size(0).width.0, image.size(0).height.0),
                    (2400, 1500)
                );
            }
        }
    }

    #[test]
    fn hue_shift_keeps_luma_and_leaves_grays_alone() {
        let green = HueShift::new(0x22C55E);
        assert_eq!(green.apply([40, 40, 40]), [40, 40, 40]);
        let source = [60u8, 90, 200];
        let shifted = green.apply(source);
        assert!(shifted[1] > shifted[0] && shifted[1] > shifted[2]);
        let drift = luma(shifted.map(f32::from)) - luma(source.map(f32::from));
        assert!(drift.abs() < 1.5, "luma drifted by {drift}");
    }

    #[test]
    fn hue_shift_stays_in_range_near_white_and_black() {
        let rose = HueShift::new(0xF43F5E);
        for source in [[250u8, 252, 255], [0, 0, 30], [255, 255, 255], [0, 0, 0]] {
            let shifted = rose.apply(source);
            let drift = luma(shifted.map(f32::from)) - luma(source.map(f32::from));
            assert!(drift.abs() < 1.5, "{source:?} became {shifted:?}");
        }
    }

    #[test]
    fn the_image_always_covers_the_view() {
        let image = RenderImage::new(vec![Frame::new(image::RgbaImage::new(24, 15))]);
        for (width, height) in [(1120., 760.), (720., 1200.), (2600., 600.)] {
            let view = Bounds::new(point(px(20.), px(20.)), size(px(width), px(height)));
            for sway in [-0.5, 0., 0.5] {
                let placed = cover(view, &image, 1.05, sway);
                assert!(placed.left() <= view.left() && placed.right() >= view.right());
                assert!(placed.top() <= view.top() && placed.bottom() >= view.bottom());
            }
        }
    }
}
