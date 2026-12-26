//! 从属项分叉：主项打开后，从属行从它下方展开，每行由一条圆角分叉线连回主项。
//!
//! - 用户打开主项：高度展开，行依次淡入，分叉线从上到下逐条画出（先强调色，再褪为描边色）；
//! - 进入页面时主项已打开：直接落在终态，不播放；
//! - 悬停某行：通向它的那条线过渡为强调色。
//!
//! 连线是一个独立小视图（见 [`crate::motion`] 模块说明）：悬停与画线的动画帧只重建它自己。
//! 各行标题的纵坐标由 [`BranchTips::tip`] 在 prepaint 时量得，行高变化后连线自动对齐。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, BorderStyle, Bounds, ContentMask, Context, Corners, Edges, Element, ElementId,
    Entity, GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, ParentElement as _,
    Pixels, Point, Render, RenderOnce, Size, Style, Styled as _, Window, canvas, div, point, px,
    quad, relative, size, transparent_black,
};
use gpui_base::{Transition, transition};
use gpui_component::ActiveTheme as _;

use fluxdown_ui_theme::active_theme;

use crate::motion::{detached_view, level_transition};

/// 单条分叉线画完的时长。
const DRAW: Duration = Duration::from_millis(260);
/// 相邻两条线的起画间隔。
const STAGGER: Duration = Duration::from_millis(60);
/// 画完后从强调色褪为描边色的时长。
const SETTLE: Duration = Duration::from_millis(320);
/// 相邻两行淡入的错开量（占展开进度的比例）。
const ROW_STAGGER: f32 = 0.12;
/// 行位置变化小于此值不重画，避免亚像素抖动。
const TIP_EPSILON: Pixels = px(0.25);

/// 分叉线的几何与颜色。横坐标都相对分叉容器左缘。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BranchStyle {
    /// 主干横坐标。
    pub trunk_x: Pixels,
    /// 分叉末端横坐标（停在行文字之前）。
    pub tip_x: Pixels,
    pub radius: Pixels,
    pub width: Pixels,
    /// 静止时的线色；相邻分叉的主干互相重叠，须为不透明色。
    pub line: Hsla,
    pub accent: Hsla,
}

/// 主干、分叉末端、从属行文字相对主项文字左缘的偏移（100% 基准值）。
const TRUNK_OFFSET: f32 = 5.75;
const TIP_OFFSET: f32 = 18.;
const INDENT_OFFSET: f32 = 28.;
const RADIUS: f32 = 8.;
const LINE_WIDTH: f32 = 1.5;

impl BranchStyle {
    /// 标准分叉外观；`text_x` 为主项文字左缘。
    #[must_use]
    pub fn new(text_x: Pixels, cx: &App) -> Self {
        let theme = active_theme(cx);
        let colors = &theme.tokens().colors;
        Self {
            trunk_x: text_x + theme.text_extent(TRUNK_OFFSET),
            tip_x: text_x + theme.text_extent(TIP_OFFSET),
            radius: theme.text_extent(RADIUS),
            width: px(LINE_WIDTH),
            line: colors.border,
            accent: colors.primary,
        }
    }

    /// 从属行文字相对主项文字左缘的缩进。
    #[must_use]
    pub fn indent(cx: &App) -> Pixels {
        active_theme(cx).text_extent(INDENT_OFFSET)
    }
}

type TipCells = Rc<RefCell<Vec<Option<Pixels>>>>;

/// 分叉容器交给各行的句柄：登记行标题位置、上报悬停。
#[derive(Clone)]
pub struct BranchTips {
    lines: Entity<Lines>,
    tips: TipCells,
    origin: Rc<Cell<Pixels>>,
}

impl BranchTips {
    /// 第 `index` 行的连线落点：放进 `relative` 的标题行内，铺满它，连线对准其垂直中点。
    pub fn tip(&self, index: usize) -> impl IntoElement + use<> {
        let Self {
            lines,
            tips,
            origin,
        } = self.clone();
        canvas(
            move |bounds, _, cx| {
                let y = bounds.center().y - origin.get();
                let moved = {
                    let mut tips = tips.borrow_mut();
                    match tips.get_mut(index) {
                        Some(slot) if slot.is_none_or(|old| (old - y).abs() > TIP_EPSILON) => {
                            *slot = Some(y);
                            true
                        }
                        _ => false,
                    }
                };
                if moved {
                    lines.update(cx, |_, cx| cx.notify());
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// 第 `index` 行的悬停变化。
    pub fn set_hovered(&self, index: usize, hovered: bool, cx: &mut App) {
        self.lines.update(cx, |lines, cx| {
            let next = match (hovered, lines.hovered) {
                (true, _) => Some(index),
                (false, Some(current)) if current == index => None,
                (false, current) => current,
            };
            if lines.hovered != next {
                lines.hovered = next;
                cx.notify();
            }
        });
    }
}

type BuildRows = Box<dyn FnOnce(&BranchTips, &mut Window, &mut App) -> Vec<AnyElement>>;

/// 从属行容器。收起后不构建行。
#[derive(IntoElement)]
pub struct Branch {
    id: ElementId,
    open: bool,
    count: usize,
    style: BranchStyle,
    build: BuildRows,
}

impl Branch {
    /// `count` 是 `build` 返回的行数；第 i 行应调用 [`BranchTips::tip`]`(i)`。
    pub fn new(
        id: impl Into<ElementId>,
        open: bool,
        count: usize,
        style: BranchStyle,
        build: impl FnOnce(&BranchTips, &mut Window, &mut App) -> Vec<AnyElement> + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            open,
            count,
            style,
            build: Box::new(build),
        }
    }
}

impl RenderOnce for Branch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            open,
            count,
            style,
            build,
        } = self;
        let motion = cx.theme().motion_tokens();
        let policy = Transition::new(motion.duration_slow).easing(motion.easing_move.clone());
        let (progress, lines, tips) = window.with_id(id.clone(), |window| {
            let progress = transition("open", if open { 1. } else { 0. }, policy, window, cx);
            let tips = window.with_global_id(ElementId::from("tips"), |global_id, window| {
                window.with_element_state(global_id, |state: Option<TipCells>, _| {
                    let state = state.unwrap_or_default();
                    (state.clone(), state)
                })
            });
            tips.borrow_mut().resize(count, None);
            // 收起时也保留连线视图：它据 `open` 的变化判断「用户刚打开」。
            let cells = tips.clone();
            let lines = detached_view(
                ElementId::from("lines"),
                LinesProps { open, count, style },
                window,
                cx,
                |props, _| Lines {
                    props,
                    tips: cells,
                    hovered: None,
                    play: false,
                    started: None,
                },
                |lines, props| {
                    if props.open != lines.props.open {
                        lines.play = props.open;
                        lines.started = None;
                        lines.hovered = None;
                    }
                    lines.props = props;
                },
            );
            (progress, lines, tips)
        });
        if !open && progress <= 0. {
            return div().into_any_element();
        }

        let origin = Rc::new(Cell::new(px(0.)));
        let handle = BranchTips {
            lines: lines.clone(),
            tips,
            origin: origin.clone(),
        };
        let rows = build(&handle, window, cx);
        let content = div()
            .relative()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .child(div().absolute().inset_0().child(lines))
            .children(rows.into_iter().enumerate().map(|(index, row)| {
                div()
                    .w_full()
                    .opacity(row_progress(progress, index, count))
                    .child(row)
            }));
        Reveal::new(id, progress, content)
            .origin(origin)
            .into_any_element()
    }
}

/// 第 `index` 行的淡入进度：各行依次起步，总进度到 1 时全部到 1。
fn row_progress(progress: f32, index: usize, count: usize) -> f32 {
    let lag = ROW_STAGGER * count.saturating_sub(1) as f32;
    (progress * (1. + lag) - ROW_STAGGER * index as f32).clamp(0., 1.)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LinesProps {
    open: bool,
    count: usize,
    style: BranchStyle,
}

struct Lines {
    props: LinesProps,
    tips: TipCells,
    hovered: Option<usize>,
    /// 用户刚打开主项：下次渲染起画。
    play: bool,
    started: Option<Instant>,
}

/// 一条线在某一时刻的样子：已画出的比例与强调色占比。
fn line_phase(elapsed: Option<Duration>, index: usize) -> (f32, f32) {
    let Some(elapsed) = elapsed else {
        return (1., 0.);
    };
    let delay = STAGGER * u32::try_from(index).unwrap_or(u32::MAX);
    let local = elapsed.saturating_sub(delay);
    let draw = (local.as_secs_f32() / DRAW.as_secs_f32()).min(1.);
    let settle = (local.saturating_sub(DRAW).as_secs_f32() / SETTLE.as_secs_f32()).min(1.);
    // ease-out：起笔快、收笔缓。
    (1. - (1. - draw).powi(3), 1. - settle)
}

impl Render for Lines {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let LinesProps { count, style, .. } = self.props;
        let now = cx.background_executor().now();
        if std::mem::take(&mut self.play) {
            self.started = (!cx.reduce_motion()).then_some(now);
        }
        let total =
            DRAW + SETTLE + STAGGER * u32::try_from(count.saturating_sub(1)).unwrap_or(u32::MAX);
        let elapsed = self
            .started
            .map(|started| now.saturating_duration_since(started))
            .filter(|elapsed| *elapsed < total);
        if elapsed.is_some() {
            window.request_animation_frame();
        } else {
            self.started = None;
        }
        let hovers: Vec<f32> = (0..count)
            .map(|index| {
                let target = if self.hovered == Some(index) { 1. } else { 0. };
                level_transition(index, target, window, cx)
            })
            .collect();
        let tips = self.tips.clone();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let tips = tips.borrow();
                let stroke = |tip: Pixels, fraction: f32, color: Hsla, window: &mut Window| {
                    paint_line(bounds.origin, style, tip, fraction, color, window);
                };
                for (index, tip) in tips.iter().enumerate() {
                    let Some(tip) = *tip else { continue };
                    let (drawn, accent) = line_phase(elapsed, index);
                    let color = style.line.blend(style.accent.opacity(accent));
                    stroke(tip, drawn, color, window);
                }
                // 悬停线最后画，盖住与其他分叉共用的主干。
                for (tip, hover) in tips.iter().zip(&hovers) {
                    if let Some(tip) = *tip
                        && *hover > 0.
                    {
                        stroke(tip, 1., style.accent.opacity(*hover), window);
                    }
                }
            },
        )
        .size_full()
    }
}

/// 一条线所占矩形（相对容器左上角）：左边框是主干，下边框是通向行的横线，左下圆角是拐弯。
fn line_bounds(style: BranchStyle, tip: Pixels) -> Bounds<Pixels> {
    let half = style.width * 0.5;
    Bounds {
        origin: point(style.trunk_x - half, px(0.)),
        size: size(
            (style.tip_x - style.trunk_x + half).max(px(0.)),
            (tip + half).max(px(0.)),
        ),
    }
}

/// 从主项起沿线画出 `fraction` 时可见的部分：先向下长到行高，拐弯处起再向右长到末端。
fn drawn_size(full: Size<Pixels>, radius: Pixels, width: Pixels, fraction: f32) -> Size<Pixels> {
    let elbow = (full.height - radius).max(px(0.));
    let travelled = (elbow + full.width) * fraction.clamp(0., 1.);
    let past_elbow = (travelled - elbow).max(px(0.));
    size(
        (width + past_elbow).min(full.width),
        if past_elbow > px(0.) {
            full.height
        } else {
            travelled
        },
    )
}

fn paint_line(
    origin: Point<Pixels>,
    style: BranchStyle,
    tip: Pixels,
    fraction: f32,
    color: Hsla,
    window: &mut Window,
) {
    let mut bounds = line_bounds(style, tip);
    bounds.origin += origin;
    let radius = style.radius.min(bounds.size.height).min(bounds.size.width);
    let visible = Bounds {
        origin: bounds.origin,
        size: drawn_size(bounds.size, radius, style.width, fraction),
    };
    window.with_content_mask(Some(ContentMask { bounds: visible }), |window| {
        window.paint_quad(quad(
            bounds,
            Corners {
                bottom_left: radius,
                ..Corners::default()
            },
            transparent_black(),
            Edges {
                left: style.width,
                bottom: style.width,
                ..Edges::default()
            },
            color,
            BorderStyle::Solid,
        ));
    });
}

/// 按进度裁剪高度的容器。
///
/// 与 `gpui_base::MotionReveal` 的差别：进度为 1 时高度由内容决定，首帧就正确；页面打开时已
/// 展开的内容不会先塌成 0 再弹开。
pub struct Reveal {
    id: ElementId,
    progress: f32,
    child: AnyElement,
    origin: Option<Rc<Cell<Pixels>>>,
}

impl Reveal {
    #[must_use]
    pub fn new(id: impl Into<ElementId>, progress: f32, child: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            progress: progress.clamp(0., 1.),
            child: div().flex_none().w_full().child(child).into_any_element(),
            origin: None,
        }
    }

    /// 在子元素 prepaint 之前写入本容器顶边的窗口纵坐标。
    fn origin(mut self, origin: Rc<Cell<Pixels>>) -> Self {
        self.origin = Some(origin);
        self
    }
}

impl Element for Reveal {
    type RequestLayoutState = LayoutId;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, LayoutId) {
        let child = self.child.request_layout(window, cx);
        let mut style = Style {
            display: gpui::Display::Flex,
            flex_direction: gpui::FlexDirection::Column,
            flex_shrink: 0.,
            ..Style::default()
        };
        style.size.width = relative(1.).into();
        if self.progress < 1. {
            let height = global_id.map_or(px(0.), |global_id| {
                window.with_element_state(global_id, |state: Option<Pixels>, _| {
                    let height = state.unwrap_or_default();
                    (height, height)
                })
            });
            style.size.height = (height * self.progress).into();
        }
        (window.request_layout(style, [child], cx), child)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child: &mut LayoutId,
        window: &mut Window,
        cx: &mut App,
    ) {
        let natural = window.layout_bounds(*child).size.height;
        let changed = global_id.is_some_and(|global_id| {
            window.with_element_state(global_id, |state: Option<Pixels>, _| {
                (state != Some(natural), natural)
            })
        });
        // 展开首帧还不知道内容高度，量得后补一帧。
        if changed && self.progress < 1. {
            window.request_animation_frame();
        }
        if let Some(origin) = &self.origin {
            origin.set(bounds.top());
        }
        let mask = (self.progress < 1.).then_some(ContentMask { bounds });
        window.with_content_mask(mask, |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut LayoutId,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let mask = (self.progress < 1.).then_some(ContentMask { bounds });
        window.with_content_mask(mask, |window| self.child.paint(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> BranchStyle {
        BranchStyle {
            trunk_x: px(20.),
            tip_x: px(34.),
            radius: px(8.),
            width: px(1.5),
            line: gpui::black(),
            accent: gpui::blue(),
        }
    }

    #[test]
    fn line_ends_at_row_tip_and_draws_from_parent() {
        let style = style();
        let line = line_bounds(style, px(40.));
        assert_eq!(line.top(), px(0.));
        assert_eq!(line.right(), px(34.));
        // 横线以行标题中线为中心。
        assert_eq!(line.bottom() - style.width * 0.5, px(40.));

        let drawn = |fraction| drawn_size(line.size, style.radius, style.width, fraction);
        assert_eq!(drawn(0.).height, px(0.));
        assert_eq!(drawn(1.), line.size);
        let half = drawn(0.5);
        assert_eq!(half.width, style.width);
        assert!(half.height > px(15.) && half.height < line.size.height - style.radius);
    }

    #[test]
    fn every_row_and_line_reaches_its_final_state() {
        for count in 1..6 {
            for index in 0..count {
                assert!((row_progress(1., index, count) - 1.).abs() < 1e-5);
                assert!(row_progress(0., index, count).abs() < f32::EPSILON);
                let end = DRAW + SETTLE + STAGGER * (count as u32 - 1);
                assert_eq!(line_phase(Some(end), index), (1., 0.));
            }
        }
        assert_eq!(line_phase(None, 3), (1., 0.));
    }
}
