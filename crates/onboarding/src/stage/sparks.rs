//! 前景火花：点击炸开、沿弧线流动、面板碎开；盖在界面之上，散尽后不再请求帧。

use std::{cell::RefCell, f32::consts::TAU, rc::Rc, time::Instant};

use fluxdown_ui_components::Rng;
use gpui::{
    App, Bounds, Context, Hsla, IntoElement, ParentElement as _, Pixels, Point, Render, Rgba,
    Styled as _, Window, canvas, div,
};

use super::dot::paint_dot;
use crate::{
    motion::{frame_step, now},
    palette::rotate_hue,
};

/// 同屏上限。
const CAPACITY: usize = 1400;
/// 每颗火花在主题色两侧的色相偏移（度）。
const HUE_SPREAD: f32 = 34.;
/// 流动时陆续出发的时间跨度（s）。
const STREAM_SPREAD: f32 = 0.8;

type Spot = (f32, f32);

enum Path {
    /// 受阻力与重力的自由飞散。
    Free { at: Spot, velocity: Spot },
    /// 沿二次曲线从起点到终点。
    Arc { from: Spot, bend: Spot, to: Spot },
}

struct Spark {
    path: Path,
    /// 负值表示尚未出发。
    age: f32,
    life: f32,
    radius: f32,
    color: Hsla,
}

struct Sparks {
    list: Vec<Spark>,
    rng: Rng,
    last: Option<Instant>,
}

impl Sparks {
    fn push(&mut self, spark: Spark) {
        if self.list.len() < CAPACITY {
            self.list.push(spark);
        }
    }

    fn color(&mut self, base: Rgba) -> Hsla {
        let turn = self.rng.range(-HUE_SPREAD, HUE_SPREAD);
        rotate_hue(base, turn).into()
    }

    fn step(&mut self, dt: f32) {
        let drag = (-dt * 2.6).exp();
        self.list.retain_mut(|spark| {
            spark.age += dt;
            if spark.age > 0.
                && let Path::Free { at, velocity } = &mut spark.path
            {
                velocity.0 *= drag;
                velocity.1 = velocity.1 * drag + 130. * dt;
                at.0 += velocity.0 * dt;
                at.1 += velocity.1 * dt;
            }
            spark.age < spark.life
        });
    }

    fn paint(&self, window: &mut Window, cx: &App) {
        for spark in &self.list {
            if spark.age < 0. {
                continue;
            }
            let t = spark.age / spark.life;
            let ((x, y), radius, alpha) = match &spark.path {
                Path::Free { at, .. } => (*at, spark.radius * (1. - t * 0.6), 1. - t * t),
                Path::Arc { from, bend, to } => {
                    let along = t * t * (3. - 2. * t);
                    let rest = 1. - along;
                    let blend = |a: f32, b: f32, c: f32| {
                        rest * rest * a + 2. * rest * along * b + along * along * c
                    };
                    (
                        (blend(from.0, bend.0, to.0), blend(from.1, bend.1, to.1)),
                        spark.radius,
                        (t * 6.).min(1.),
                    )
                }
            };
            paint_dot(window, cx, x, y, radius * 2., spark.color.opacity(alpha));
        }
    }

    fn frame(&mut self, view: Bounds<Pixels>, window: &mut Window, cx: &App) {
        if self.list.is_empty() {
            self.last = None;
            return;
        }
        let time = now(cx);
        self.step(frame_step(self.last, time));
        self.last = Some(time);
        window.paint_layer(view, |window| self.paint(window, cx));
        window.request_animation_frame();
    }
}

/// 铺满引导界面的火花层，画在最上面，不参与命中。
pub(crate) struct SparksView {
    sparks: Rc<RefCell<Sparks>>,
}

impl SparksView {
    pub(crate) fn new() -> Self {
        Self {
            sparks: Rc::new(RefCell::new(Sparks {
                list: Vec::new(),
                rng: Rng::new(0xF1A5),
                last: None,
            })),
        }
    }

    fn emit(&self, cx: &mut Context<Self>, emit: impl FnOnce(&mut Sparks)) {
        if cx.reduce_motion() {
            return;
        }
        emit(&mut self.sparks.borrow_mut());
        cx.notify();
    }

    /// 从一点炸开。
    pub(crate) fn burst(
        &mut self,
        at: Point<Pixels>,
        count: usize,
        power: f32,
        color: Rgba,
        cx: &mut Context<Self>,
    ) {
        self.emit(cx, |sparks| {
            for _ in 0..count {
                let angle = sparks.rng.range(0., TAU);
                let speed = sparks.rng.range(60., 430.) * power;
                let spark = Spark {
                    path: Path::Free {
                        at: spot(at),
                        velocity: (angle.cos() * speed, angle.sin() * speed),
                    },
                    age: 0.,
                    life: sparks.rng.range(0.45, 1.),
                    radius: sparks.rng.range(1.2, 3.6),
                    color: sparks.color(color),
                };
                sparks.push(spark);
            }
        });
    }

    /// 沿弧线从 `from` 流向 `to`；最后一颗在 [`STREAM_MILLIS`] 前后到达。
    pub(crate) fn stream(
        &mut self,
        from: Point<Pixels>,
        to: Point<Pixels>,
        count: usize,
        spread: f32,
        color: Rgba,
        cx: &mut Context<Self>,
    ) {
        let (from, to) = (spot(from), spot(to));
        self.emit(cx, |sparks| {
            for index in 0..count {
                let rng = &mut sparks.rng;
                let start = (
                    from.0 + rng.range(-spread, spread),
                    from.1 + rng.range(-spread / 2., spread / 2.),
                );
                let end = (to.0 + rng.range(-spread, spread), to.1 + rng.range(-9., 9.));
                let spark = Spark {
                    path: Path::Arc {
                        from: start,
                        bend: (
                            (start.0 + end.0) / 2.,
                            start.1.min(end.1) - rng.range(30., 150.),
                        ),
                        to: end,
                    },
                    age: -(index as f32 / count as f32) * STREAM_SPREAD,
                    life: rng.range(0.55, 0.8),
                    radius: rng.range(1.6, 3.8),
                    color: sparks.color(color),
                };
                sparks.push(spark);
            }
        });
    }

    /// 一块区域自左向右碎成火花。
    pub(crate) fn dissolve(
        &mut self,
        area: Bounds<Pixels>,
        count: usize,
        color: Rgba,
        cx: &mut Context<Self>,
    ) {
        let (left, top) = spot(area.origin);
        let (width, height) = (f32::from(area.size.width), f32::from(area.size.height));
        self.emit(cx, |sparks| {
            for _ in 0..count {
                let across = sparks.rng.unit();
                let spark = Spark {
                    path: Path::Free {
                        at: (left + across * width, top + sparks.rng.range(0., height)),
                        velocity: (sparks.rng.range(20., 230.), sparks.rng.range(-170., 30.)),
                    },
                    age: -across * 0.22,
                    life: sparks.rng.range(0.4, 0.95),
                    radius: sparks.rng.range(1.2, 3.4),
                    color: sparks.color(color),
                };
                sparks.push(spark);
            }
        });
    }
}

fn spot(point: Point<Pixels>) -> Spot {
    (point.x.into(), point.y.into())
}

/// 流动开始后第 `elapsed` 秒已到达的比例（0..=1）：先到的在约 0.6 s，全部到达约在 1.45 s。
pub(crate) fn arrived(elapsed: f32) -> f32 {
    ((elapsed - 0.6) / 0.85).clamp(0., 1.)
}

/// 流动从开始到基本全部到达的毫秒数。
pub(crate) const STREAM_MILLIS: u64 = 1450;

impl Render for SparksView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let sparks = self.sparks.clone();
        div().size_full().child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| sparks.borrow_mut().frame(bounds, window, cx),
            )
            .size_full(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sparks() -> Sparks {
        Sparks {
            list: Vec::new(),
            rng: Rng::new(1),
            last: None,
        }
    }

    fn spark(age: f32, path: Path) -> Spark {
        Spark {
            path,
            age,
            life: 0.5,
            radius: 2.,
            color: gpui::white(),
        }
    }

    #[test]
    fn waiting_sparks_hold_still_until_they_start() {
        let mut sparks = sparks();
        sparks.push(spark(
            -0.2,
            Path::Free {
                at: (10., 10.),
                velocity: (100., 0.),
            },
        ));
        sparks.step(0.1);
        assert!(matches!(
            sparks.list[0].path,
            Path::Free { at: (10., 10.), .. }
        ));
        sparks.step(0.15);
        assert!(matches!(sparks.list[0].path, Path::Free { at: (x, _), .. } if x > 10.));
        for _ in 0..10 {
            sparks.step(0.1);
        }
        assert!(sparks.list.is_empty());
    }

    #[test]
    fn the_list_is_capped() {
        let mut sparks = sparks();
        for _ in 0..CAPACITY + 10 {
            sparks.push(spark(
                0.,
                Path::Arc {
                    from: (0., 0.),
                    bend: (0., 0.),
                    to: (0., 0.),
                },
            ));
        }
        assert_eq!(sparks.list.len(), CAPACITY);
    }

    #[test]
    fn arrival_ends_with_the_stream() {
        assert_eq!(arrived(0.), 0.);
        assert_eq!(arrived(STREAM_MILLIS as f32 / 1000.), 1.);
    }
}
