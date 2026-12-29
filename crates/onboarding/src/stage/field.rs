//! 粒子场：几千颗圆点排成图标，弹簧归位；停稳后不再请求帧。

use std::{
    cell::RefCell,
    collections::HashMap,
    f32::consts::TAU,
    rc::Rc,
    time::{Duration, Instant},
};

use fluxdown_ui_components::Rng;
use gpui::{
    App, Bounds, Context, Hsla, IntoElement, ParentElement as _, Pixels, Point, Render, Rgba,
    Styled as _, Window, canvas, div,
};

use super::{
    dot::{Anchor, paint_dot},
    glyph::{Glyph, Mask, Slot, outline},
};
use crate::{
    motion::{frame_step, lerp, now},
    palette::mix,
};

/// 粒子数上限。
pub(crate) const CAPACITY: usize = 3400;
/// 收拢成一点时的粒子数与散布半径（px）。
const CORE_COUNT: usize = 1400;
const CORE_RADIUS: f32 = 26.;
/// 描边粒子的点径（px）。
const OUTLINE_DOT: f32 = 2.4;
/// 冲击波前沿的速度（px/s）、厚度（px）与寿命（s）。
const SHOCK_SPEED: f32 = 1100.;
const SHOCK_WIDTH: f32 = 110.;
const SHOCK_LIFE: f32 = 1.1;
/// 落点洗牌的种子：固定，外框变化重排时每颗粒子仍去原来的位置。
const SHUFFLE: u64 = 0xCA5D;
/// 指针连续移动的判定间隔：隔得更久视为重新进入，不推开粒子。
const POINTER_GAP: Duration = Duration::from_millis(120);

struct Particle {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    target: Slot,
    /// 不透明度，也用来判断是否已散尽。
    alpha: f32,
    /// 归位的先后。
    order: f32,
    tint: usize,
    live: bool,
}

struct Shock {
    x: f32,
    y: f32,
    power: f32,
    age: f32,
}

#[derive(Default)]
struct Pointer {
    x: f32,
    y: f32,
    strength: f32,
    at: Option<Instant>,
}

/// 想要的形状。
enum Shape {
    /// 散开并淡出。
    Scattered,
    /// 图形铺在探针外框正中；`laid` 是已经铺过的外框与缩放，外框变化（改窗口大小）时原地重排。
    Glyph {
        glyph: Glyph,
        anchor: Anchor,
        laid: Option<(Bounds<Pixels>, f32)>,
    },
    /// 已经给定的落点。
    Fixed,
}

struct Field {
    particles: Vec<Particle>,
    shape: Shape,
    /// 归位进度与速度（1/s）。
    form: f32,
    form_speed: f32,
    dot: f32,
    tints: [Hsla; 3],
    pointer: Pointer,
    shocks: Vec<Shock>,
    masks: HashMap<Glyph, Option<Mask>>,
    rng: Rng,
    last: Option<Instant>,
}

impl Field {
    fn new() -> Self {
        Self {
            particles: Vec::new(),
            shape: Shape::Scattered,
            form: 0.,
            form_speed: 1.,
            dot: 3.,
            tints: [gpui::white(); 3],
            pointer: Pointer::default(),
            shocks: Vec::new(),
            masks: HashMap::new(),
            rng: Rng::new(0x5EED),
            last: None,
        }
    }

    fn scatter(&mut self) {
        self.shape = Shape::Scattered;
        self.form = 0.;
        for particle in &mut self.particles {
            particle.live = false;
            particle.vx += self.rng.range(-160., 160.);
            particle.vy += self.rng.range(-160., 160.);
        }
    }

    /// 让粒子飞向新落点；`spread` 是新粒子冒出来时离落点的距离尺度（取窗口高度）。
    fn fly_to(&mut self, slots: Vec<Slot>, dot: f32, spread: f32) {
        self.form = 0.;
        self.assign(slots, dot, spread);
    }

    fn assign(&mut self, mut slots: Vec<Slot>, dot: f32, spread: f32) {
        self.dot = dot;
        // 洗牌，让粒子交错飞行而不是逐行铺开。
        let mut shuffle = Rng::new(SHUFFLE);
        for index in (1..slots.len()).rev() {
            let other = (shuffle.unit() * (index + 1) as f32) as usize;
            slots.swap(index, other.min(index));
        }
        slots.truncate(CAPACITY);
        while self.particles.len() < slots.len() {
            self.particles.push(Particle {
                x: 0.,
                y: 0.,
                vx: 0.,
                vy: 0.,
                target: Slot {
                    x: 0.,
                    y: 0.,
                    scale: 1.,
                },
                alpha: 0.,
                order: self.rng.unit(),
                tint: ((self.rng.unit().powf(1.4) * 3.) as usize).min(2),
                live: false,
            });
        }
        for (index, particle) in self.particles.iter_mut().enumerate() {
            let Some(slot) = slots.get(index) else {
                particle.live = false;
                continue;
            };
            if particle.alpha < 0.02 {
                let angle = self.rng.range(0., TAU);
                let distance = self.rng.range(0.16, 0.55) * spread;
                particle.x = slot.x + angle.cos() * distance;
                particle.y = slot.y + angle.sin() * distance;
                particle.vx = 0.;
                particle.vy = 0.;
            }
            particle.live = true;
            particle.target = *slot;
        }
    }

    /// 直接落到终态（减弱动态效果）。
    fn settle(&mut self) {
        self.form = 1.;
        self.shocks.clear();
        self.pointer.strength = 0.;
        for particle in &mut self.particles {
            particle.alpha = if particle.live { 1. } else { 0. };
            particle.x = particle.target.x;
            particle.y = particle.target.y;
            particle.vx = 0.;
            particle.vy = 0.;
        }
    }

    /// 探针有了（新的）外框就把图形铺上去；返回是否仍在等首次布局。
    fn lay_out(&mut self, view: Bounds<Pixels>, scale_factor: f32, cx: &App) -> bool {
        let Shape::Glyph {
            glyph,
            anchor,
            laid,
        } = &mut self.shape
        else {
            return false;
        };
        let area = anchor.get();
        if area.is_empty() {
            return true;
        }
        if *laid == Some((area, scale_factor)) {
            return false;
        }
        let first = laid.replace((area, scale_factor)).is_none();
        let glyph = *glyph;
        let mask = self
            .masks
            .entry(glyph)
            .or_insert_with(|| glyph.mask(&cx.svg_renderer()));
        let Some(mask) = mask else {
            return false;
        };
        let (slots, pitch) = mask.slots(area, scale_factor);
        if first {
            self.fly_to(slots, pitch, f32::from(view.size.height));
        } else {
            // 只是外框变了（改窗口大小）：原地重排，不重新飞一次。
            self.assign(slots, pitch, 0.);
        }
        false
    }

    /// 推进一步；返回是否仍在运动。
    fn step(&mut self, dt: f32) -> bool {
        let forming = !matches!(self.shape, Shape::Scattered);
        if forming {
            self.form = (self.form + dt * self.form_speed).min(1.);
        }
        for shock in &mut self.shocks {
            shock.age += dt;
        }
        self.shocks.retain(|shock| shock.age < SHOCK_LIFE);
        self.pointer.strength *= (-dt * 5.).exp();
        let (fade_in, fade_out) = (1. - (-dt * 5.).exp(), 1. - (-dt * 3.4).exp());
        let mut motion = 0f32;
        for particle in &mut self.particles {
            if !particle.live && particle.alpha < 0.004 {
                particle.alpha = 0.;
                continue;
            }
            let held = if particle.live {
                ((self.form - particle.order * 0.5) / 0.4).clamp(0., 1.)
            } else {
                0.
            };
            if held > 0. {
                particle.vx += (particle.target.x - particle.x) * held * 95. * dt;
                particle.vy += (particle.target.y - particle.y) * held * 95. * dt;
            }
            if self.pointer.strength > 0.02 {
                let (dx, dy) = (particle.x - self.pointer.x, particle.y - self.pointer.y);
                let square = dx * dx + dy * dy;
                if square < 7000. {
                    let push = (-square / 1500.).exp() * self.pointer.strength * 5200. * dt;
                    let distance = square.sqrt() + 1.;
                    particle.vx += dx / distance * push;
                    particle.vy += dy / distance * push;
                }
            }
            for shock in &self.shocks {
                let (dx, dy) = (particle.x - shock.x, particle.y - shock.y);
                let distance = dx.hypot(dy) + 1.;
                let front = (distance - shock.age * SHOCK_SPEED) / SHOCK_WIDTH;
                if front * front < 6. {
                    let push = (-front * front - shock.age * 2.).exp()
                        * shock.power
                        * (4200. + 5200. * particle.order)
                        * dt;
                    particle.vx += dx / distance * push;
                    particle.vy += dy / distance * push;
                }
            }
            let drag = (-dt * lerp(2., 11., held)).exp();
            particle.vx *= drag;
            particle.vy *= drag;
            particle.x += particle.vx * dt;
            particle.y += particle.vy * dt;
            let (fading, astray) = if particle.live {
                particle.alpha += (1. - particle.alpha) * fade_in;
                let (dx, dy) = (
                    particle.target.x - particle.x,
                    particle.target.y - particle.y,
                );
                (1. - particle.alpha, dx.abs() + dy.abs())
            } else {
                particle.alpha -= particle.alpha * fade_out;
                (particle.alpha, 0.)
            };
            // 折返的一瞬速度为零，还得看离落点多远。
            motion = motion
                .max(particle.vx.abs() + particle.vy.abs())
                .max(astray * 4.)
                .max(fading * 100.);
        }
        // 冲击波还在路上：粒子此刻静止，也要等它到。
        let awaiting =
            !self.shocks.is_empty() && self.particles.iter().any(|particle| particle.alpha > 0.);
        motion > 1.5 || awaiting || (forming && self.form < 1.)
    }

    fn paint(&self, window: &mut Window, cx: &App) {
        for particle in &self.particles {
            if particle.alpha > 0.01
                && let Some(tint) = self.tints.get(particle.tint)
            {
                paint_dot(
                    window,
                    cx,
                    particle.x,
                    particle.y,
                    self.dot * particle.target.scale,
                    tint.opacity(particle.alpha),
                );
            }
        }
    }

    fn frame(&mut self, view: Bounds<Pixels>, window: &mut Window, cx: &App) {
        let waiting = self.lay_out(view, window.scale_factor(), cx);
        let moving = if cx.reduce_motion() {
            self.settle();
            false
        } else {
            let time = now(cx);
            let dt = frame_step(self.last, time);
            self.last = Some(time);
            self.step(dt)
        };
        window.paint_layer(view, |window| self.paint(window, cx));
        if moving || waiting {
            window.request_animation_frame();
        } else {
            self.last = None;
        }
    }
}

/// 铺满引导界面的粒子层，画在背景之上、面板之下。
pub(crate) struct FieldView {
    field: Rc<RefCell<Field>>,
}

impl FieldView {
    pub(crate) fn new() -> Self {
        Self {
            field: Rc::new(RefCell::new(Field::new())),
        }
    }

    /// 粒子在两色之间取三档。
    pub(crate) fn tint(&mut self, from: Rgba, to: Rgba, cx: &mut Context<Self>) {
        self.field.borrow_mut().tints = [0., 0.5, 1.].map(|t| mix(from, to, t).into());
        cx.notify();
    }

    /// 在探针外框正中排成图形。
    pub(crate) fn form(&mut self, glyph: Glyph, anchor: &Anchor, cx: &mut Context<Self>) {
        let mut field = self.field.borrow_mut();
        field.form_speed = 0.95;
        field.shape = Shape::Glyph {
            glyph,
            anchor: anchor.clone(),
            laid: None,
        };
        cx.notify();
    }

    pub(crate) fn scatter(&mut self, cx: &mut Context<Self>) {
        self.field.borrow_mut().scatter();
        cx.notify();
    }

    /// 收拢成一点。
    pub(crate) fn collapse(&mut self, center: Point<Pixels>, spread: f32, cx: &mut Context<Self>) {
        let mut field = self.field.borrow_mut();
        let slots = (0..CORE_COUNT)
            .map(|_| {
                let angle = field.rng.range(0., TAU);
                let distance = field.rng.range(0., CORE_RADIUS);
                Slot {
                    x: f32::from(center.x) + angle.cos() * distance,
                    y: f32::from(center.y) + angle.sin() * distance,
                    scale: 1.,
                }
            })
            .collect();
        field.shape = Shape::Fixed;
        field.form_speed = 3.4;
        field.fly_to(slots, 3., spread);
        cx.notify();
    }

    /// 描出一组区域的边框。
    pub(crate) fn trace(
        &mut self,
        regions: &[Bounds<Pixels>],
        spread: f32,
        cx: &mut Context<Self>,
    ) {
        let mut field = self.field.borrow_mut();
        field.shape = Shape::Fixed;
        field.form_speed = 1.7;
        field.fly_to(outline(regions, CAPACITY), OUTLINE_DOT, spread);
        cx.notify();
    }

    /// 从 `at` 推开周围粒子，随后归位。
    pub(crate) fn shock(&mut self, at: Point<Pixels>, power: f32, cx: &mut Context<Self>) {
        if cx.reduce_motion() {
            return;
        }
        self.field.borrow_mut().shocks.push(Shock {
            x: at.x.into(),
            y: at.y.into(),
            power,
            age: 0.,
        });
        cx.notify();
    }

    /// 指针移动：越快推得越开。粒子都散尽时不重画。
    pub(crate) fn point(&mut self, at: Point<Pixels>, height: f32, cx: &mut Context<Self>) {
        if cx.reduce_motion() {
            return;
        }
        let time = now(cx);
        let mut field = self.field.borrow_mut();
        let (x, y) = (f32::from(at.x), f32::from(at.y));
        let elapsed = field
            .pointer
            .at
            .map(|last| time.saturating_duration_since(last));
        let speed = elapsed.map_or(0., |elapsed| {
            (x - field.pointer.x).hypot(y - field.pointer.y)
                / height.max(1.)
                / elapsed.as_secs_f32().max(0.008)
        });
        let visible = field.particles.iter().any(|particle| particle.alpha > 0.);
        field.pointer.x = x;
        field.pointer.y = y;
        field.pointer.at = Some(time);
        if visible && elapsed.is_some_and(|elapsed| elapsed < POINTER_GAP) {
            field.pointer.strength = (0.3 + speed).min(1.);
            cx.notify();
        }
    }
}

impl Render for FieldView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let field = self.field.clone();
        div().size_full().child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| field.borrow_mut().frame(bounds, window, cx),
            )
            .size_full(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f32 = 1. / 60.;

    fn slot(x: f32, y: f32) -> Slot {
        Slot { x, y, scale: 1. }
    }

    fn formed(slots: Vec<Slot>) -> Field {
        let mut field = Field::new();
        field.shape = Shape::Fixed;
        field.fly_to(slots, 3., 600.);
        field
    }

    /// 推进到静止；返回用掉的帧数。
    fn run(field: &mut Field) -> usize {
        (1..=1200)
            .find(|_| !field.step(FRAME))
            .expect("the field comes to rest")
    }

    #[test]
    fn particles_settle_on_their_slots_and_stop_asking_for_frames() {
        let mut field = formed((0..200).map(|index| slot(index as f32, 40.)).collect());
        run(&mut field);
        for particle in &field.particles {
            assert!((particle.x - particle.target.x).abs() < 0.6);
            assert!((particle.y - 40.).abs() < 0.6);
            assert!(particle.alpha > 0.98);
        }
    }

    #[test]
    fn a_smaller_shape_releases_the_surplus() {
        let mut field = formed((0..200).map(|index| slot(index as f32, 0.)).collect());
        run(&mut field);
        field.fly_to(vec![slot(5., 5.); 50], 3., 600.);
        run(&mut field);
        let visible = |particle: &&Particle| particle.alpha > 0.01;
        assert_eq!(field.particles.iter().filter(visible).count(), 50);
        field.scatter();
        run(&mut field);
        assert_eq!(field.particles.iter().filter(visible).count(), 0);
    }

    #[test]
    fn a_shock_pushes_particles_away_and_they_return() {
        let mut field = formed(vec![slot(100., 0.)]);
        run(&mut field);
        field.shocks.push(Shock {
            x: 0.,
            y: 0.,
            power: 1.,
            age: 0.,
        });
        let farthest = (0..30).fold(0f32, |farthest, _| {
            field.step(FRAME);
            farthest.max(field.particles[0].x)
        });
        assert!(farthest > 110., "pushed to {farthest}");
        run(&mut field);
        assert!((field.particles[0].x - 100.).abs() < 0.6);
    }

    #[test]
    fn a_distant_shock_still_arrives() {
        let mut field = formed(vec![slot(100., 0.)]);
        run(&mut field);
        field.shocks.push(Shock {
            x: -700.,
            y: 0.,
            power: 1.,
            age: 0.,
        });
        let mut farthest = 0f32;
        while field.step(FRAME) {
            farthest = farthest.max(field.particles[0].x);
        }
        assert!(farthest > 102., "pushed to {farthest}");
        assert!((field.particles[0].x - 100.).abs() < 0.6);
    }

    #[test]
    fn never_exceeds_the_particle_budget() {
        let field = formed(vec![slot(0., 0.); CAPACITY * 2]);
        assert_eq!(field.particles.len(), CAPACITY);
    }
}
