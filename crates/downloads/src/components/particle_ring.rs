//! 任务详情「来源构成」的粒子进度环。
//!
//! 点亮的弧长 = 下载进度：显示值向真实进度指数缓动，前沿柔和推进；弧内按来源构成顺序分色，
//! 分段交界处的粒子按各自的色偏错落混杂，而不是一刀切。未点亮部分是低透明度的尘埃。
//! 粒子大小 / 景深 / 闪烁节奏各不相同，少量亮星带光晕；布局种子取自任务 id，每个任务一套散布。
//!
//! 环的中线会蛇形拐弯：下载中或指针悬停时，两道反向的径向波沿环游动；环本身是一根闭合的
//! 弹性弦（分段弹簧 + 张力），指针掠过时把附近一段沿径向拨弯，弯折顺着环向两侧传开、衰减。
//! 中线偏移经软限幅，向内不压到中心文字。
//!
//! 每个粒子系在自己的落点上（欠阻尼弹簧）：指针掠过时受径向斥力与指针速度拖拽而偏离，
//! 近处粒子被照亮、尘埃染上主色，离开后带着余振回位。下载中有沿已点亮弧流动的光脉冲，
//! 进度头向后甩出火花；观察中进度走满（下载完成）时一道光沿整环扫过一次，打开详情时的入场
//! 填充不扫光。
//!
//! gpui-fast Retained Mode：动画帧只重建本视图，宿主详情页不观察它（见 `pitfalls.md`
//! 状态层条）。进度追平、指针离开、弯折与游动平息、余振衰减且任务不在下载时停止请求帧；
//! 系统「减弱动态效果」时直接画静止终态。

use std::{
    cell::RefCell,
    f32::consts::{FRAC_PI_2, TAU},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    rc::Rc,
    time::Instant,
};

use gpui::{
    Bounds, BoxShadow, Context, Corners, Hsla, InteractiveElement as _, IntoElement,
    MouseMoveEvent, ParentElement as _, Pixels, Point, Render, Rgba,
    StatefulInteractiveElement as _, Styled as _, Window, canvas, div, fill, point, px, size,
};

/// 粒子数：基准尺寸下环带约 6700 px²，这个密度点亮后读得出完整的环。
const PARTICLE_COUNT: usize = 600;
/// 进度头火花池容量（预分配，帧内不再分配）。
const SPARK_CAPACITY: usize = 48;
/// 设计基准半径（px）：粒子尺寸、力场半径与位移按实际半径等比缩放。
const REFERENCE_RADIUS: f32 = 70.;
/// 环带中线 / 半厚度占半径的比例（与原环形图外径 66、内径 46 同一观感，中心文字装得下）。
const MID_RADIUS: f32 = 0.8;
const HALF_THICKNESS: f32 = 0.135;
/// 少数粒子散逸到环带外的车道倍率。
const STRAY_LANE: f32 = 1.3;
/// 粒子沿径向呼吸的幅度（基准 px）。
const BREATH: f32 = 0.9;
/// 中线径向偏移的软上限（占半径）：向内留足中心文字，向外不出视图。
const BEND_INWARD: f32 = 0.045;
const BEND_OUTWARD: f32 = 0.04;
/// 弹性弦的分段数与动力学：张力让弯折沿环传播（约 0.3 圈/s），回复力与阻尼让它平息。
const BEND_SEGMENTS: usize = 72;
const BEND_TENSION: f32 = 400.;
const BEND_K: f32 = 40.;
const BEND_DAMPING: f32 = 3.;
/// 指针拨弯的作用半径（基准 px）、正对时的推力与沿指针径向速度的拖拽（占半径）。
const BEND_REACH: f32 = 34.;
const BEND_PUSH: f32 = 9.;
const BEND_DRAG: f32 = 0.6;
const BEND_REST: f32 = 1e-3;
/// 游动波幅（占半径）：下载中 / 指针悬停时的目标，及缓动速率与相速度（rad/s）。
const FLOW_ACTIVE: f32 = 0.028;
const FLOW_HOVER: f32 = 0.018;
const FLOW_EASE_RATE: f32 = 2.;
const FLOW_SPEED: f32 = 1.6;
const FLOW_REST: f32 = 1e-3;
/// 显示进度追赶真实进度的指数速率（1/s）。
const PROGRESS_EASE_RATE: f32 = 2.2;
/// 显示进度与目标之差小于此值即落位。
const PROGRESS_SNAP: f32 = 5e-4;
/// 视为满环的阈值：此后不再有前沿与接缝。
const FULL: f32 = 1. - 1e-4;
/// 前沿两侧的柔和过渡宽度（整环比例）。
const EDGE_SOFTNESS: f32 = 0.012;
/// 进度头后方发热的长度（整环比例）。
const HEAD_HEAT_SPAN: f32 = 0.05;
/// 落点弹簧：ω ≈ 9.5 rad/s，阻尼比 ≈ 0.4，约 1 s 回位并带一两次余振。
const SPRING_K: f32 = 90.;
const SPRING_DAMPING: f32 = 7.5;
/// 指针斥力作用半径 / 照亮半径（基准 px）。
const POINTER_REACH: f32 = 30.;
const POINTER_GLOW_REACH: f32 = 44.;
/// 指针正对粒子时的斥力加速度（基准 px/s²）；平衡位移约 POINTER_PUSH / SPRING_K。
const POINTER_PUSH: f32 = 1500.;
/// 指针速度拖拽系数（1/s）：快速划过时粒子被带出一道尾迹。
const POINTER_DRAG: f32 = 5.;
/// 指针停住后速度衰减速率（1/s）：移动事件停了，拖拽也随之消失。
const POINTER_VELOCITY_DECAY: f32 = 10.;
const POINTER_MAX_SPEED: f32 = 2400.;
/// 下载中进度头每秒甩出的火花数。
const SPARK_RATE: f32 = 24.;
/// 满环扫光一圈的时长（s）。
const SHIMMER_SECONDS: f32 = 1.4;
/// 单步最长时长：窗口卡顿或长时间未绘制后不至于一步跳飞。
const MAX_STEP: f32 = 1. / 30.;
/// 每帧最多绘制的粒子光晕数（模糊阴影较贵）。
const MAX_HALOS: usize = 40;

/// 点亮弧内的一段来源。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RingSlice {
    pub(crate) color: Hsla,
    /// 占点亮弧的比例；各段之和为 1。
    pub(crate) share: f32,
}

/// 宿主每次渲染交给粒子环的输入；与上次相同则不打扰动画。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RingInput {
    /// 粒子布局种子（[`seed_for`] 按任务 id 派生）；变化即重新散布并入场。
    pub(crate) seed: u64,
    /// 点亮弧长占整环的比例（0..=1）。
    pub(crate) progress: f32,
    /// 下载中：光脉冲沿点亮弧流动，进度头甩出火花。
    pub(crate) active: bool,
    /// 点亮弧内按顺序排列的分色段。
    pub(crate) slices: Vec<RingSlice>,
    /// 未点亮尘埃的颜色。
    pub(crate) dust: Hsla,
}

/// 任务 id → 粒子布局种子。
pub(crate) fn seed_for(task_id: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    task_id.hash(&mut hasher);
    hasher.finish()
}

/// 粒子进度环视图：宿主持有实体并在渲染时经 [`Self::set_input`] 推送输入。
pub(crate) struct ParticleRing {
    sim: Rc<RefCell<RingSim>>,
}

impl ParticleRing {
    pub(crate) fn new() -> Self {
        Self {
            sim: Rc::new(RefCell::new(RingSim::new())),
        }
    }

    /// 输入变化时更新并重绘；相同输入不写状态、不通知。
    pub(crate) fn set_input(&mut self, input: RingInput, cx: &mut Context<Self>) {
        let mut sim = self.sim.borrow_mut();
        if sim.input.as_ref() == Some(&input) {
            return;
        }
        sim.apply(input, cx.reduce_motion());
        drop(sim);
        cx.notify();
    }
}

impl Render for ParticleRing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reduce_motion = cx.reduce_motion();
        if !reduce_motion && self.sim.borrow().animating {
            window.request_animation_frame();
        }
        let sim = Rc::clone(&self.sim);
        div()
            .id("source-particle-ring")
            .size_full()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if cx.reduce_motion() {
                    return;
                }
                this.sim
                    .borrow_mut()
                    .pointer_moved(event.position, Instant::now());
                cx.notify();
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.sim.borrow_mut().pointer = None;
                    cx.notify();
                }
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        sim.borrow_mut()
                            .frame(bounds, Instant::now(), reduce_motion, window);
                    },
                )
                .size_full(),
            )
    }
}

/// SplitMix64：确定性伪随机，同一种子得到同一散布（删除灰飞的尘埃散布也用它）。
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// [0, 1) 均匀分布。
    pub(crate) fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    pub(crate) fn range(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.unit()
    }
}

struct Particle {
    /// 落点在环上的位置（整环比例，12 点钟起顺时针）；点亮判定只看它，不随摆动闪烁。
    angle: f32,
    /// 径向车道（以半厚度为单位，三角分布集中在中线，少数散逸到环带外）。
    lane: f32,
    /// 基准半径（px）。
    radius: f32,
    /// 景深 0..1：越大越亮、对指针越敏感。
    depth: f32,
    /// 分段交界的色偏 -1..1。
    tint: f32,
    phase: f32,
    freq: f32,
    sparkle: bool,
    offset: (f32, f32),
    velocity: (f32, f32),
    /// 指针照亮程度（平滑过渡）。
    glow: f32,
}

impl Particle {
    /// 落点（含呼吸、轻摆与中线拐弯）。
    fn home(&self, geometry: Geometry, clock: f32, centerline: &Centerline) -> (f32, f32) {
        let breath = BREATH * (self.freq * clock + self.phase).sin();
        let sway = 0.0035 * (0.7 * self.freq * clock + 2. * self.phase).sin();
        let angle = self.angle + sway;
        let radial = geometry.radius
            * (MID_RADIUS + centerline.offset(angle) + self.lane * HALF_THICKNESS)
            + breath * geometry.scale;
        geometry.at(angle, radial)
    }
}

/// 环的中线：游动波 + 弹性弦弯折，给出任一位置的径向偏移（占半径）。
struct Centerline {
    /// 各分段的径向弯折及其速度（预分配，长度 [`BEND_SEGMENTS`]）。
    bend: Vec<f32>,
    bend_velocity: Vec<f32>,
    /// 游动波幅与相位。
    flow: f32,
    flow_phase: f32,
}

impl Centerline {
    fn new() -> Self {
        Self {
            bend: vec![0.; BEND_SEGMENTS],
            bend_velocity: vec![0.; BEND_SEGMENTS],
            flow: 0.,
            flow_phase: 0.,
        }
    }

    fn reset(&mut self) {
        self.bend.fill(0.);
        self.bend_velocity.fill(0.);
        self.flow = 0.;
        self.flow_phase = 0.;
    }

    /// 环上位置 `angle`（整环比例）的中线偏移，经软限幅。
    fn offset(&self, angle: f32) -> f32 {
        let turn = angle * TAU;
        let wave = if self.flow > 0. {
            self.flow
                * ((3. * turn - self.flow_phase).sin()
                    + 0.45 * (5. * turn + 0.6 * self.flow_phase + 1.1).sin())
                / 1.45
        } else {
            0.
        };
        let at = angle.rem_euclid(1.) * BEND_SEGMENTS as f32;
        let index = (at as usize).min(BEND_SEGMENTS - 1);
        let next = (index + 1) % BEND_SEGMENTS;
        let bend = lerp(self.bend[index], self.bend[next], at - index as f32);
        soft_limit(wave + bend)
    }

    /// 推进一步；返回中线是否仍在运动。
    fn step(
        &mut self,
        geometry: Geometry,
        pointer: Option<&Pointer>,
        active: bool,
        dt: f32,
    ) -> bool {
        let target = if active { FLOW_ACTIVE } else { 0. } + pointer.map_or(0., |_| FLOW_HOVER);
        self.flow += (target - self.flow) * (1. - (-FLOW_EASE_RATE * dt).exp());
        if target == 0. && self.flow < FLOW_REST {
            self.flow = 0.;
        }
        if self.flow > 0. {
            self.flow_phase = (self.flow_phase + FLOW_SPEED * dt).rem_euclid(TAU);
        }

        let reach = BEND_REACH * geometry.scale;
        // 先按上一状态算加速度写进速度（半隐式欧拉），再统一积分位置。
        for index in 0..BEND_SEGMENTS {
            let previous = self.bend[(index + BEND_SEGMENTS - 1) % BEND_SEGMENTS];
            let next = self.bend[(index + 1) % BEND_SEGMENTS];
            let here = self.bend[index];
            let mut accel = BEND_TENSION * (previous + next - 2. * here)
                - BEND_K * here
                - BEND_DAMPING * self.bend_velocity[index];
            if let Some(pointer) = pointer {
                let angle = index as f32 / BEND_SEGMENTS as f32;
                let theta = angle * TAU - FRAC_PI_2;
                let (rx, ry) = (theta.cos(), theta.sin());
                let radial = geometry.radius * (MID_RADIUS + here);
                let (x, y) = (geometry.cx + radial * rx, geometry.cy + radial * ry);
                let (dx, dy) = (x - pointer.x, y - pointer.y);
                let distance = dx.hypot(dy);
                if distance < reach {
                    let falloff = (1. - distance / reach).powi(2);
                    // 沿径向避开指针：指针在环内侧就往外弯，在外侧就往内弯。
                    let away = (dx * rx + dy * ry).signum();
                    let sweep = (pointer.vx * rx + pointer.vy * ry) / geometry.radius;
                    accel += falloff * (BEND_PUSH * away + BEND_DRAG * sweep);
                }
            }
            self.bend_velocity[index] += accel * dt;
        }
        let mut restless = self.flow > 0.;
        for (bend, velocity) in self.bend.iter_mut().zip(&self.bend_velocity) {
            *bend += velocity * dt;
            restless |= bend.abs() > BEND_REST || velocity.abs() > BEND_REST * 10.;
        }
        if !restless {
            self.bend.fill(0.);
            self.bend_velocity.fill(0.);
        }
        restless
    }
}

/// 软限幅：小偏移原样通过，大偏移平滑逼近 [-BEND_INWARD, BEND_OUTWARD]。
fn soft_limit(offset: f32) -> f32 {
    if offset >= 0. {
        BEND_OUTWARD * (offset / BEND_OUTWARD).tanh()
    } else {
        BEND_INWARD * (offset / BEND_INWARD).tanh()
    }
}

struct Spark {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    age: f32,
    life: f32,
    radius: f32,
    color: Hsla,
}

struct Pointer {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    at: Instant,
}

#[derive(Clone, Copy)]
struct Geometry {
    cx: f32,
    cy: f32,
    radius: f32,
    scale: f32,
}

impl Geometry {
    fn new(bounds: Bounds<Pixels>) -> Self {
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        let radius = width.min(height) / 2.;
        Self {
            cx: f32::from(bounds.origin.x) + width / 2.,
            cy: f32::from(bounds.origin.y) + height / 2.,
            radius,
            scale: radius / REFERENCE_RADIUS,
        }
    }

    /// 环上位置（整环比例）+ 半径 → 窗口坐标。
    fn at(self, angle: f32, radial: f32) -> (f32, f32) {
        let theta = angle * TAU - FRAC_PI_2;
        (
            self.cx + radial * theta.cos(),
            self.cy + radial * theta.sin(),
        )
    }
}

struct RingSim {
    input: Option<RingInput>,
    particles: Vec<Particle>,
    sparks: Vec<Spark>,
    centerline: Centerline,
    rng: Rng,
    /// 当前显示的点亮比例。
    shown: f32,
    /// 动画时钟（s），只在动画期间前进，停帧后恢复不跳变。
    clock: f32,
    last_frame: Option<Instant>,
    pointer: Option<Pointer>,
    spark_debt: f32,
    /// 满环扫光已进行的时长。
    shimmer: Option<f32>,
    /// 本次散布后目标进度由未满变为满（观察中完成）：显示进度追满时扫光一次。
    /// 打开详情时已完成的任务只播入场填充，不再多扫一圈。
    shimmer_armed: bool,
    animating: bool,
}

impl RingSim {
    fn new() -> Self {
        Self {
            input: None,
            particles: Vec::with_capacity(PARTICLE_COUNT),
            sparks: Vec::with_capacity(SPARK_CAPACITY),
            centerline: Centerline::new(),
            rng: Rng(0),
            shown: 0.,
            clock: 0.,
            last_frame: None,
            pointer: None,
            spark_debt: 0.,
            shimmer: None,
            shimmer_armed: false,
            animating: false,
        }
    }

    fn apply(&mut self, input: RingInput, reduce_motion: bool) {
        if self.input.as_ref().is_none_or(|old| old.seed != input.seed) {
            self.rng = Rng(input.seed);
            self.scatter(!reduce_motion);
            self.centerline.reset();
            self.sparks.clear();
            self.spark_debt = 0.;
            self.shimmer = None;
            self.shimmer_armed = false;
            self.shown = if reduce_motion { input.progress } else { 0. };
        } else if self
            .input
            .as_ref()
            .is_some_and(|old| old.progress < FULL && input.progress >= FULL)
        {
            self.shimmer_armed = true;
        }
        self.input = Some(input);
        self.animating = !reduce_motion;
    }

    /// 重新散布粒子；`entrance` 时从环外散落处弹回落点。
    fn scatter(&mut self, entrance: bool) {
        self.particles.clear();
        let rng = &mut self.rng;
        for index in 0..PARTICLE_COUNT {
            // 分层抖动：沿环均匀又不成格子。
            let angle = (index as f32 + rng.unit()) / PARTICLE_COUNT as f32;
            let mut lane = rng.unit() + rng.unit() - 1.;
            if rng.unit() < 0.06 {
                lane *= STRAY_LANE;
            }
            let roll = rng.unit();
            let sparkle = roll > 0.965;
            let radius = if sparkle {
                rng.range(1.7, 2.2)
            } else {
                0.55 + 1.05 * roll.powf(2.2)
            };
            let theta = angle * TAU - FRAC_PI_2;
            let offset = if entrance {
                let out = rng.range(6., 22.);
                let side = rng.range(-6., 6.);
                (
                    out * theta.cos() - side * theta.sin(),
                    out * theta.sin() + side * theta.cos(),
                )
            } else {
                (0., 0.)
            };
            self.particles.push(Particle {
                angle,
                lane,
                radius,
                depth: rng.unit(),
                tint: rng.range(-1., 1.),
                phase: rng.unit() * TAU,
                freq: rng.range(0.6, 1.8),
                sparkle,
                offset,
                velocity: (0., 0.),
                glow: 0.,
            });
        }
    }
    fn pointer_moved(&mut self, position: Point<Pixels>, now: Instant) {
        let (x, y) = (f32::from(position.x), f32::from(position.y));
        let (vx, vy) = match &self.pointer {
            Some(last) => {
                let dt = now.duration_since(last.at).as_secs_f32().max(1. / 240.);
                let (ix, iy) = ((x - last.x) / dt, (y - last.y) / dt);
                let speed = ix.hypot(iy);
                let cap = if speed > POINTER_MAX_SPEED {
                    POINTER_MAX_SPEED / speed
                } else {
                    1.
                };
                (
                    0.5 * last.vx + 0.5 * ix * cap,
                    0.5 * last.vy + 0.5 * iy * cap,
                )
            }
            None => (0., 0.),
        };
        self.pointer = Some(Pointer {
            x,
            y,
            vx,
            vy,
            at: now,
        });
        self.animating = true;
    }

    fn frame(
        &mut self,
        bounds: Bounds<Pixels>,
        now: Instant,
        reduce_motion: bool,
        window: &mut Window,
    ) {
        let Some(input) = self.input.take() else {
            return;
        };
        let geometry = Geometry::new(bounds);
        if reduce_motion {
            self.settle(input.progress);
        } else {
            self.step(&input, geometry, now);
        }
        self.paint(&input, geometry, window);
        self.input = Some(input);
    }

    /// 减弱动态效果：直接落到终态（正圆，不拐弯）。
    fn settle(&mut self, progress: f32) {
        self.shown = progress;
        for particle in &mut self.particles {
            particle.offset = (0., 0.);
            particle.velocity = (0., 0.);
            particle.glow = 0.;
        }
        self.centerline.reset();
        self.sparks.clear();
        self.shimmer = None;
        self.pointer = None;
        self.animating = false;
        self.last_frame = None;
    }

    fn step(&mut self, input: &RingInput, geometry: Geometry, now: Instant) {
        let dt = self
            .last_frame
            .map_or(1. / 60., |last| now.duration_since(last).as_secs_f32())
            .clamp(0., MAX_STEP);
        self.clock += dt;

        let before = self.shown;
        self.shown += (input.progress - self.shown) * (1. - (-PROGRESS_EASE_RATE * dt).exp());
        if (input.progress - self.shown).abs() < PROGRESS_SNAP {
            self.shown = input.progress;
        }
        if self.shimmer_armed && before < FULL && self.shown >= FULL {
            self.shimmer = Some(0.);
            self.shimmer_armed = false;
        }
        self.shimmer = self
            .shimmer
            .map(|elapsed| elapsed + dt)
            .filter(|elapsed| *elapsed < SHIMMER_SECONDS * 1.15);

        let emitting = input.active && self.shown > 0. && self.shown < FULL;
        if emitting {
            self.spark_debt += dt * SPARK_RATE;
            let color = slice_color(&input.slices, 0.9999, input.dust);
            while self.spark_debt >= 1. {
                self.spark_debt -= 1.;
                self.emit_spark(geometry, color);
            }
        } else {
            self.spark_debt = 0.;
        }

        if let Some(pointer) = &mut self.pointer {
            let decay = (-POINTER_VELOCITY_DECAY * dt).exp();
            pointer.vx *= decay;
            pointer.vy *= decay;
        }
        let pointer = self.pointer.as_ref();
        let bending = self.centerline.step(geometry, pointer, input.active, dt);
        let reach = POINTER_REACH * geometry.scale;
        let glow_reach = POINTER_GLOW_REACH * geometry.scale;
        let glow_blend = 1. - (-12. * dt).exp();
        let mut restless = false;
        for particle in &mut self.particles {
            let (hx, hy) = particle.home(geometry, self.clock, &self.centerline);
            let (x, y) = (hx + particle.offset.0, hy + particle.offset.1);
            let mut ax = -SPRING_K * particle.offset.0 - SPRING_DAMPING * particle.velocity.0;
            let mut ay = -SPRING_K * particle.offset.1 - SPRING_DAMPING * particle.velocity.1;
            let mut glow_target = 0.;
            if let Some(pointer) = pointer {
                let (dx, dy) = (x - pointer.x, y - pointer.y);
                let distance = dx.hypot(dy).max(0.5);
                if distance < reach {
                    let falloff = (1. - distance / reach).powi(2);
                    let push =
                        POINTER_PUSH * geometry.scale * falloff * (0.55 + 0.9 * particle.depth);
                    ax += dx / distance * push;
                    ay += dy / distance * push;
                    let drag = POINTER_DRAG * falloff * (0.4 + particle.depth);
                    ax += pointer.vx * drag;
                    ay += pointer.vy * drag;
                }
                glow_target = smoothstep(glow_reach, 0., distance);
            }
            particle.velocity.0 += ax * dt;
            particle.velocity.1 += ay * dt;
            particle.offset.0 += particle.velocity.0 * dt;
            particle.offset.1 += particle.velocity.1 * dt;
            particle.glow += (glow_target - particle.glow) * glow_blend;
            if particle.glow < 1e-3 && glow_target == 0. {
                particle.glow = 0.;
            }
            restless |= particle.glow > 0.
                || particle.offset.0.hypot(particle.offset.1) > 0.05
                || particle.velocity.0.hypot(particle.velocity.1) > 0.2;
        }

        let drag = (-1.8 * dt).exp();
        let mut sparks_alive = false;
        for spark in &mut self.sparks {
            if spark.age >= spark.life {
                continue;
            }
            spark.age += dt;
            if let Some(pointer) = pointer {
                let (dx, dy) = (spark.x - pointer.x, spark.y - pointer.y);
                let distance = dx.hypot(dy).max(0.5);
                if distance < reach {
                    let push =
                        0.6 * POINTER_PUSH * geometry.scale * (1. - distance / reach).powi(2);
                    spark.vx += dx / distance * push * dt;
                    spark.vy += dy / distance * push * dt;
                }
            }
            spark.vx *= drag;
            spark.vy *= drag;
            spark.x += spark.vx * dt;
            spark.y += spark.vy * dt;
            sparks_alive |= spark.age < spark.life;
        }

        self.animating = self.shown != input.progress
            || self.pointer.is_some()
            || bending
            || restless
            || sparks_alive
            || self.shimmer.is_some()
            || input.active;
        self.last_frame = self.animating.then_some(now);
    }

    /// 进度头在拐弯后的中线上的位置（车道 `lane`）。
    fn head(&self, geometry: Geometry, lane: f32) -> (f32, f32) {
        let radial = geometry.radius
            * (MID_RADIUS + self.centerline.offset(self.shown) + lane * HALF_THICKNESS);
        geometry.at(self.shown, radial)
    }

    /// 从进度头甩出一粒火花：向后（逆进度方向）飘散，略偏外侧。
    fn emit_spark(&mut self, geometry: Geometry, color: Hsla) {
        let lane = self.rng.range(-0.7, 0.7);
        let (x, y) = self.head(geometry, lane);
        let theta = self.shown * TAU - FRAC_PI_2;
        let (tx, ty) = (-theta.sin(), theta.cos());
        let (rx, ry) = (theta.cos(), theta.sin());
        let rng = &mut self.rng;
        let back = rng.range(8., 26.) * geometry.scale;
        let out = rng.range(-10., 16.) * geometry.scale;
        let spark = Spark {
            x,
            y,
            vx: -tx * back + rx * out,
            vy: -ty * back + ry * out,
            age: 0.,
            life: rng.range(0.7, 1.4),
            radius: rng.range(0.6, 1.3),
            color,
        };
        if let Some(slot) = self.sparks.iter_mut().find(|slot| slot.age >= slot.life) {
            *slot = spark;
        } else if self.sparks.len() < SPARK_CAPACITY {
            self.sparks.push(spark);
        }
    }

    fn paint(&self, input: &RingInput, geometry: Geometry, window: &mut Window) {
        let shown = self.shown;
        let clock = self.clock;
        let pointer_tint = input.slices.first().map_or(input.dust, |slice| slice.color);
        let pulse = input
            .active
            .then(|| (clock * 0.32).fract() * shown)
            .filter(|_| shown < FULL);
        let shimmer = self.shimmer.map(|elapsed| elapsed / SHIMMER_SECONDS);
        let mut halos = 0;
        // 先画尘埃再画点亮的粒子，亮点始终压在暗点之上。
        for lit_pass in [false, true] {
            for particle in &self.particles {
                let lit = litness(particle.angle, shown);
                if (lit >= 0.5) != lit_pass {
                    continue;
                }
                let (hx, hy) = particle.home(geometry, clock, &self.centerline);
                let (x, y) = (hx + particle.offset.0, hy + particle.offset.1);
                let twinkle = if particle.sparkle {
                    0.55 + 0.45 * (particle.freq * 2.6 * clock + particle.phase * 3.).sin()
                } else {
                    0.85 + 0.15 * (particle.freq * 2.1 * clock + particle.phase * 3.).sin()
                };
                let behind = shown - particle.angle;
                let heat = if shown < FULL && (0. ..HEAD_HEAT_SPAN).contains(&behind) {
                    (1. - behind / HEAD_HEAT_SPAN).powi(2)
                } else {
                    0.
                };
                let pulse_boost = pulse.map_or(0., |at| 0.5 * bump((particle.angle - at) / 0.035));
                let shimmer_boost =
                    shimmer.map_or(0., |at| 0.8 * bump((particle.angle - at) / 0.06));
                let boost =
                    (lit * (0.8 * heat + pulse_boost + shimmer_boost) + particle.glow).min(1.4);

                let dust = if particle.glow > 0. {
                    mix(input.dust, pointer_tint, 0.7 * particle.glow)
                } else {
                    input.dust
                };
                let color = if lit <= 0. {
                    dust
                } else {
                    let along =
                        (particle.angle / shown.max(1e-4) + 0.02 * particle.tint).clamp(0., 0.9999);
                    let lit_color = slice_color(&input.slices, along, input.dust);
                    if lit >= 1. {
                        lit_color
                    } else {
                        mix(dust, lit_color, lit)
                    }
                };
                let dust_alpha = 0.16 + 0.16 * particle.depth + 0.5 * particle.glow;
                let lit_alpha = (0.55 + 0.35 * particle.depth) * twinkle + 0.35 * boost;
                let alpha = lerp(dust_alpha, lit_alpha, lit).clamp(0., 1.);
                let radius =
                    (particle.radius * geometry.scale * lerp(0.8, 1., lit) * (1. + 0.45 * boost))
                        .max(0.5);
                let halo = (lit_pass
                    && halos < MAX_HALOS
                    && ((particle.sparkle && twinkle > 0.75) || boost > 0.45))
                    .then(|| {
                        halos += 1;
                        (color.opacity(0.35 + 0.25 * boost.min(1.)), radius * 3.2)
                    });
                paint_dot(window, x, y, radius, color.opacity(alpha), halo);
            }
        }

        if shown > 0. && shown < FULL {
            let (x, y) = self.head(geometry, 0.);
            let color = slice_color(&input.slices, 0.9999, input.dust);
            let radius = 1.6 * geometry.scale;
            let strength = if input.active { 0.6 } else { 0.35 };
            paint_dot(
                window,
                x,
                y,
                radius,
                color.opacity(0.95),
                Some((color.opacity(strength), radius * 5.)),
            );
        }

        for spark in &self.sparks {
            if spark.age >= spark.life {
                continue;
            }
            let left = 1. - spark.age / spark.life;
            let radius = (spark.radius * geometry.scale * (0.4 + 0.6 * left)).max(0.4);
            paint_dot(
                window,
                spark.x,
                spark.y,
                radius,
                spark.color.opacity(0.9 * left.powf(1.6)),
                None,
            );
        }
    }
}

/// 圆点；`halo` = (光晕色, 模糊半径)。
fn paint_dot(
    window: &mut Window,
    x: f32,
    y: f32,
    radius: f32,
    color: Hsla,
    halo: Option<(Hsla, f32)>,
) {
    let bounds = Bounds::new(
        point(px(x - radius), px(y - radius)),
        size(px(2. * radius), px(2. * radius)),
    );
    if let Some((glow, blur)) = halo {
        window.paint_drop_shadows(
            bounds,
            Corners::all(px(radius)),
            &[BoxShadow {
                color: glow,
                offset: point(px(0.), px(0.)),
                blur_radius: px(blur),
                spread_radius: px(radius * 0.5),
                inset: false,
            }],
        );
    }
    window.paint_quad(fill(bounds, color).corner_radii(px(radius)));
}

/// 环上位置 `angle` 的粒子被点亮的程度：前沿两侧柔和过渡，满环无接缝、零进度全暗。
fn litness(angle: f32, shown: f32) -> f32 {
    if shown >= FULL {
        1.
    } else if shown <= 0. {
        0.
    } else {
        smoothstep(angle - EDGE_SOFTNESS, angle + EDGE_SOFTNESS, shown)
    }
}

/// 点亮弧内位置 `along`（0..1）所在分段的颜色；没有分段时用 `fallback`。
fn slice_color(slices: &[RingSlice], along: f32, fallback: Hsla) -> Hsla {
    let mut edge = 0.;
    for slice in slices {
        edge += slice.share;
        if along < edge {
            return slice.color;
        }
    }
    slices.last().map_or(fallback, |slice| slice.color)
}

fn smoothstep(from: f32, to: f32, value: f32) -> f32 {
    let t = ((value - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

fn bump(x: f32) -> f32 {
    (-x * x).exp()
}

/// 在 RGB 空间插值（HSL 色相插值会绕色环串色）。
fn mix(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let (a, b) = (Rgba::from(from), Rgba::from(to));
    Hsla::from(Rgba {
        r: lerp(a.r, b.r, t),
        g: lerp(a.g, b.g, t),
        b: lerp(a.b, b.b, t),
        a: lerp(a.a, b.a, t),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn color(h: f32) -> Hsla {
        Hsla {
            h,
            s: 0.8,
            l: 0.5,
            a: 1.,
        }
    }

    fn settle_frames(sim: &mut RingSim, input: &RingInput) -> bool {
        let geometry = Geometry {
            cx: 70.,
            cy: 70.,
            radius: 70.,
            scale: 1.,
        };
        let start = Instant::now();
        let mut shimmered = false;
        for frame in 1..=600u32 {
            sim.step(
                input,
                geometry,
                start + Duration::from_millis(u64::from(frame) * 16),
            );
            shimmered |= sim.shimmer.is_some();
        }
        shimmered
    }

    fn input(progress: f32) -> RingInput {
        RingInput {
            seed: 7,
            progress,
            active: false,
            slices: Vec::new(),
            dust: color(0.9),
        }
    }

    #[test]
    fn shimmer_only_when_completing_while_observed() {
        // 打开已完成任务：入场填充到满，不扫光。
        let mut sim = RingSim::new();
        sim.apply(input(1.), false);
        assert!(!settle_frames(&mut sim, &input(1.)));
        assert_eq!(sim.shown, 1.);

        // 观察中由未满走到满：扫光一次。
        let mut sim = RingSim::new();
        sim.apply(input(0.5), false);
        assert!(!settle_frames(&mut sim, &input(0.5)));
        sim.apply(input(1.), false);
        assert!(settle_frames(&mut sim, &input(1.)));
    }

    #[test]
    fn full_ring_has_no_seam_and_zero_progress_is_dark() {
        assert_eq!(litness(0.999, 1.), 1.);
        assert_eq!(litness(0., 1.), 1.);
        assert_eq!(litness(0., 0.), 0.);
        assert_eq!(litness(0.5, 0.2), 0.);
        assert_eq!(litness(0.1, 0.2), 1.);
    }

    #[test]
    fn slices_follow_cumulative_shares_and_clamp_to_last() {
        let slices = [
            RingSlice {
                color: color(0.1),
                share: 0.25,
            },
            RingSlice {
                color: color(0.4),
                share: 0.75,
            },
        ];
        let dust = color(0.9);
        assert_eq!(slice_color(&slices, 0.1, dust), color(0.1));
        assert_eq!(slice_color(&slices, 0.3, dust), color(0.4));
        // 份额浮点和略小于 1 时，末端仍归最后一段而不是尘埃色。
        assert_eq!(slice_color(&slices, 1.0, dust), color(0.4));
        assert_eq!(slice_color(&[], 0.5, dust), dust);
    }

    fn geometry() -> Geometry {
        Geometry {
            cx: 70.,
            cy: 70.,
            radius: REFERENCE_RADIUS,
            scale: 1.,
        }
    }

    #[test]
    fn bend_travels_along_ring_then_settles_at_max_step() {
        let mut line = Centerline::new();
        line.bend[0] = 0.05;
        let mut reached_far = false;
        let mut settled_at = None;
        for frame in 0..600 {
            let moving = line.step(geometry(), None, false, MAX_STEP);
            reached_far |= line.bend[BEND_SEGMENTS / 8].abs() > 1e-3;
            assert!(
                line.bend.iter().all(|bend| bend.abs() <= 0.05),
                "unstable at frame {frame}"
            );
            if !moving {
                settled_at = Some(frame);
                break;
            }
        }
        assert!(reached_far, "bend never propagated along the ring");
        assert!(settled_at.is_some(), "bend never came to rest");
        assert_eq!(line.offset(0.), 0.);
    }

    #[test]
    fn pointer_bends_nearby_arc_away_from_itself() {
        let mut line = Centerline::new();
        let g = geometry();
        // 指针停在 3 点钟方向、环中线内侧：那一段往外弯，对侧几乎不动。
        let pointer = Pointer {
            x: g.cx + g.radius * (MID_RADIUS - 0.1),
            y: g.cy,
            vx: 0.,
            vy: 0.,
            at: Instant::now(),
        };
        for _ in 0..30 {
            line.step(g, Some(&pointer), false, 1. / 60.);
        }
        line.flow = 0.;
        assert!(line.offset(0.25) > 0.02, "{}", line.offset(0.25));
        assert!(line.offset(0.75).abs() < 0.005, "{}", line.offset(0.75));
    }

    #[test]
    fn centerline_offset_never_reaches_center_label() {
        assert!(soft_limit(-10.) >= -BEND_INWARD);
        assert!(soft_limit(10.) <= BEND_OUTWARD);
        // 中心两行文字（「已下载」+ 最长约 9 字符的字节数）约 68 × 40 px，角点距中心约 39.4 px。
        let innermost =
            REFERENCE_RADIUS * (MID_RADIUS - BEND_INWARD - STRAY_LANE * HALF_THICKNESS) - BREATH;
        assert!(innermost >= 34_f32.hypot(20.), "{innermost}");
        let outermost =
            REFERENCE_RADIUS * (MID_RADIUS + BEND_OUTWARD + STRAY_LANE * HALF_THICKNESS) + BREATH;
        assert!(outermost <= REFERENCE_RADIUS * 1.03, "{outermost}");
    }
}
