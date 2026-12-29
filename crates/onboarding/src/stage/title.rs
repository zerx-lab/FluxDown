//! 开场大字：逐字弹起，指针经过时被轻轻推开，点「开始」后飞散。

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use fluxdown_ui_components::Rng;
use gpui::{
    App, Bounds, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Point, Render, Role, SharedString, Size, StatefulInteractiveElement as _, Styled as _,
    TextAlign, TextRun, TransformationMatrix, Window, canvas, div, point, px,
};

use crate::{
    layout::view_bounds,
    motion::{ACCELERATE, frame_step, now, progress, spring},
};

/// 行高与字距（占字号）。
const LINE_HEIGHT: f32 = 1.08;
const TRACKING: f32 = -0.03;
/// 每行最宽占视图的比例，超出就整体缩小（译文可能很长）。
const MAX_LINE: f32 = 0.9;
/// 逐字入场的延迟与时长（ms）。
const ENTER_DELAY: u64 = 1050;
const ENTER_LINE_DELAY: u64 = 420;
const ENTER_LETTER_DELAY: u64 = 60;
const ENTER: u64 = 950;
/// 逐字飞散的错开与时长（ms）。
const LEAVE_LETTER_DELAY: u64 = 22;
const LEAVE: u64 = 460;

/// 视图尺寸下的字号。
fn font_size(view: Size<Pixels>) -> f32 {
    (f32::from(view.width) * 0.105)
        .clamp(54., 138.)
        .min(f32::from(view.height) * 0.2)
}

/// 两行标题占的高度。
pub(crate) fn height(view: Size<Pixels>) -> Pixels {
    px(2. * LINE_HEIGHT * font_size(view))
}

#[derive(Clone, Copy, Default)]
struct Letter {
    /// 被指针推开的位移（px）。
    push: (f32, f32),
    /// 飞散的位移（px）与转角（弧度）。
    fling: (f32, f32),
    turn: f32,
}

struct Letters {
    since: Instant,
    leaving: Option<Instant>,
    letters: Vec<Letter>,
    pointer: Option<(f32, f32)>,
    rng: Rng,
    last: Option<Instant>,
}

/// 某个字此刻的姿态。
struct Pose {
    offset: (f32, f32),
    turn: f32,
    alpha: f32,
    moving: bool,
}

impl Letters {
    fn pose(&self, index: usize, row: usize, column: usize, time: Instant) -> Pose {
        let letter = self.letters.get(index).copied().unwrap_or_default();
        if let Some(leaving) = self.leaving {
            let elapsed = time.saturating_duration_since(leaving);
            let t = progress(elapsed, index as u64 * LEAVE_LETTER_DELAY, LEAVE);
            let gone = ACCELERATE.sample(t);
            return Pose {
                offset: (letter.fling.0 * gone, letter.fling.1 * gone),
                turn: letter.turn * gone,
                alpha: 1. - gone,
                moving: t < 1.,
            };
        }
        let delay =
            ENTER_DELAY + row as u64 * ENTER_LINE_DELAY + column as u64 * ENTER_LETTER_DELAY;
        let t = progress(time.saturating_duration_since(self.since), delay, ENTER);
        let settled = spring(t);
        Pose {
            offset: (letter.push.0, letter.push.1 + 70. * (1. - settled)),
            turn: 5f32.to_radians() * (1. - settled),
            alpha: settled.clamp(0., 1.),
            moving: t < 1.,
        }
    }

    /// 向指针推开后的位置靠拢；返回是否仍在移动。
    fn push(&mut self, index: usize, center: (f32, f32), dt: f32) -> bool {
        let Some(letter) = self.letters.get_mut(index) else {
            return false;
        };
        let target = self.pointer.map_or((0., 0.), |(x, y)| {
            let (dx, dy) = (center.0 - x, center.1 - y);
            let distance = dx.hypot(dy);
            let push = 12. * (-distance * distance / 9000.).exp() / (distance + 1.);
            (dx * push, dy * push)
        });
        let follow = 1. - (-dt * 9.).exp();
        letter.push.0 += (target.0 - letter.push.0) * follow;
        letter.push.1 += (target.1 - letter.push.1) * follow;
        (target.0 - letter.push.0).abs() + (target.1 - letter.push.1).abs() > 0.05
    }

    fn paint(
        &mut self,
        lines: &[SharedString; 2],
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let time = now(cx);
        let dt = frame_step(self.last, time);
        let font = window.text_style().font().bold();
        let shape = |text: SharedString, size: f32, alpha: f32, window: &Window| {
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color: gpui::white().opacity(alpha),
                ..TextRun::default()
            };
            window
                .text_system()
                .shape_line(text, px(size), &[run], None)
        };
        let count = lines.iter().map(|line| line.chars().count()).sum();
        if self.letters.len() != count {
            self.letters = vec![Letter::default(); count];
        }
        let fitted = font_size(view_bounds(window).size);
        let line_height = fitted * LINE_HEIGHT;
        let widest = lines
            .iter()
            .map(|line| f32::from(shape(line.clone(), fitted, 1., window).width()))
            .fold(0., f32::max);
        let room = f32::from(bounds.size.width) * MAX_LINE;
        let size = if widest > room {
            fitted * room / widest
        } else {
            fitted
        };
        let tracking = TRACKING * size;
        let still = cx.reduce_motion();
        let scale = window.scale_factor();
        let mut moving = false;
        let mut index = 0;
        for (row, line) in lines.iter().enumerate() {
            let shaped = shape(line.clone(), size, 1., window);
            let letters = line.chars().count();
            let width = f32::from(shaped.width()) + tracking * letters.saturating_sub(1) as f32;
            let left = f32::from(bounds.center().x) - width / 2.;
            let top = f32::from(bounds.top()) + row as f32 * line_height;
            for (column, (offset, character)) in line.char_indices().enumerate() {
                let x = left + f32::from(shaped.x_for_index(offset)) + tracking * column as f32;
                let mut encoded = [0; 4];
                let text = SharedString::from(character.encode_utf8(&mut encoded).to_owned());
                let half = f32::from(shape(text.clone(), size, 1., window).width()) / 2.;
                let center = (x + half, top + line_height / 2.);
                let pose = if still {
                    Pose {
                        offset: (0., 0.),
                        turn: 0.,
                        alpha: 1.,
                        moving: false,
                    }
                } else {
                    let pushed = self.leaving.is_none() && self.push(index, center, dt);
                    let pose = self.pose(index, row, column, time);
                    moving |= pushed || pose.moving;
                    pose
                };
                index += 1;
                if pose.alpha <= 0. || character.is_whitespace() {
                    continue;
                }
                if let Err(error) = shape(text, size, pose.alpha, window).paint_transformed(
                    point(px(x), px(top)),
                    px(line_height),
                    TextAlign::Left,
                    None,
                    swing(center, pose.offset, pose.turn, scale),
                    window,
                    cx,
                ) {
                    log::debug!("onboarding title could not be painted: {error:#}");
                }
            }
        }
        if moving {
            self.last = Some(time);
            window.request_animation_frame();
        } else {
            self.last = None;
        }
    }
}

/// 绕 `center` 转 `turn` 弧度再平移 `offset`（逻辑像素），换算成图元用的物理像素变换。
fn swing(center: (f32, f32), offset: (f32, f32), turn: f32, scale: f32) -> TransformationMatrix {
    if offset == (0., 0.) && turn == 0. {
        return TransformationMatrix::unit();
    }
    let (sin, cos) = turn.sin_cos();
    let (x, y) = center;
    TransformationMatrix {
        rotation_scale: [[cos, -sin], [sin, cos]],
        translation: [
            (x + offset.0 - cos * x + sin * y) * scale,
            (y + offset.1 - sin * x - cos * y) * scale,
        ],
    }
}

pub(crate) struct TitleView {
    lines: Rc<[SharedString; 2]>,
    letters: Rc<RefCell<Letters>>,
}

impl TitleView {
    pub(crate) fn new(lines: [SharedString; 2], cx: &App) -> Self {
        Self {
            lines: Rc::new(lines),
            letters: Rc::new(RefCell::new(Letters {
                since: now(cx),
                leaving: None,
                letters: Vec::new(),
                pointer: None,
                rng: Rng::new(0x717E),
                last: None,
            })),
        }
    }

    pub(crate) fn set_lines(&mut self, lines: [SharedString; 2], cx: &mut Context<Self>) {
        self.lines = Rc::new(lines);
        cx.notify();
    }

    pub(crate) fn point(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        if cx.reduce_motion() {
            return;
        }
        self.letters.borrow_mut().pointer = Some((at.x.into(), at.y.into()));
        cx.notify();
    }

    /// 逐字飞散；[`leave_duration`] 后全部消失。
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        let mut state = self.letters.borrow_mut();
        let Letters { letters, rng, .. } = &mut *state;
        for letter in letters {
            letter.fling = (rng.range(-90., 90.), rng.range(-190., -70.));
            letter.turn = rng.range(-24., 24.).to_radians();
        }
        state.leaving = Some(now(cx));
        cx.notify();
    }
}

/// 从点「开始」到换上设置面板的间隔。
pub(crate) const fn leave_duration() -> Duration {
    Duration::from_millis(520)
}

impl Render for TitleView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let lines = self.lines.clone();
        let letters = self.letters.clone();
        div()
            .id("onboarding-title")
            .role(Role::Heading)
            .aria_label(SharedString::from(self.lines.join(" ")))
            .size_full()
            .font_weight(FontWeight::BOLD)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        letters.borrow_mut().paint(&lines, bounds, window, cx);
                    },
                )
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    #[test]
    fn a_resting_letter_is_painted_untransformed() {
        assert_eq!(
            swing((40., 60.), (0., 0.), 0., 2.),
            TransformationMatrix::unit()
        );
    }

    #[test]
    fn a_swinging_letter_keeps_its_center() {
        let matrix = swing((40., 60.), (3., -7.), 0.4, 2.);
        let center = matrix.apply(point(px(80.), px(120.)));
        assert!((f32::from(center.x) - 86.).abs() < 1e-3);
        assert!((f32::from(center.y) - 106.).abs() < 1e-3);
    }

    #[test]
    fn the_title_stays_readable_and_fits_short_windows() {
        assert_eq!(font_size(size(px(320.), px(900.))), 54.);
        assert_eq!(font_size(size(px(4000.), px(2000.))), 138.);
        assert_eq!(font_size(size(px(1920.), px(520.))), 104.);
    }
}
