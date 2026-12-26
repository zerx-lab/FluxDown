//! 删除任务的「灰飞」效果（参考 Telegram 删除消息）。
//!
//! 点下删除即开始：一道参差的前沿自左向右扫过真实的任务行，前沿身后的内容被抹去，
//! 整行化作连成一片的主题主色细沙（深浅不一，随主题切换）从前沿处飞散，受阻力减速、
//! 上飘、摇曳、缩小、淡出。扫完之后行位还空着一瞬，下方各行才缓缓上移补位，而不是
//! 瞬间顶上来让尘埃压在下一行上。
//!
//! 删除落定（任务从存储消失）通常早于扫完：此时在原位插入以快照渲染的替身行
//! （`VisibleRow::Ghost`）让扫除继续作用于真实内容；扫完后替身行移出可见行、换成
//! 收拢中的空档（[`Gap`]），表格渲染行时按空档给下方各行加纵向偏移（`render_tr`）。
//! 删除迟迟未落定（失败 / 取消）时扫除在 [`ROW_HOLD`] 后撤销，行重新露出。
//!
//! 遮罩与尘埃由独立的 [`DissolveOverlay`] 视图画在表体之上，只在播放期间逐帧重绘，
//! 不牵动下载页；替身行到期移除与撤销由浮层在帧外交给表格执行。只为视口内（含上下
//! 各一行）的行播放；视图参数变了、或行数变化不能由删除解释（同时插入新任务、分桶头
//! 消失）时放弃全部进行中的效果，行直接落位。系统「减弱动态效果」时不播放。

use std::{
    cell::RefCell,
    collections::HashMap,
    f32::consts::TAU,
    fmt, mem,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use fluxdown_ui_components::Rng;
use fluxdown_ui_theme::{Pane, active_theme};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, ContentMask, Context, Div, Entity, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Stateful,
    Styled as _, UniformListScrollHandle, WeakEntity, Window, canvas, div, fill, point, px, size,
};
use gpui_component::{h_flex, table::TableState};

use super::{DownloadColumnKind, DownloadTableDelegate, VisibleRow, table_header_height};
use crate::{
    components::file_icon::task_file_icon,
    model::{DownloadTaskView, RowKey},
};

/// 前沿扫过的速度（px/s）及扫过整行的时长上下限（s）。
const SWEEP_SPEED: f32 = 3600.;
const SWEEP_MIN: f32 = 0.18;
const SWEEP_MAX: f32 = 0.32;
/// 前沿的参差幅度（px）。
const JAG: f32 = 28.;
/// 遮罩按此高度（px）分条画出参差前沿。
const MASK_STRIP: f32 = 2.;
/// 粒子剥落后的寿命（s）。
const LIFE_MIN: f32 = 0.35;
const LIFE_MAX: f32 = 0.65;
/// 扫完后替身行再留多久才移出（s）。
const GHOST_HOLD: f32 = 0.04;
/// 空档登记后停多久开始收拢（s），及收拢时长。
const SLIDE_DELAY: f32 = 0.04;
const SLIDE_DURATION: f32 = 0.28;
/// 删除迟迟未落定时撤销扫除的时限（s）。
const ROW_HOLD: f32 = 4.;
/// 粒子运动：初速度阻尼（1/s）、向右的微风与上浮加速度（px/s²）、气流摇曳幅度与角频率。
const DRAG: f32 = 3.2;
const WIND: f32 = 15.;
const RISE: f32 = 140.;
const TURBULENCE: f32 = 30.;
const TURBULENCE_FREQ: f32 = 6.;
/// 剥落后显形（透明度 0 → 1）与微胀的时长（s）。
const APPEAR: f32 = 0.06;
/// 亮粒（稍大、更实）所占比例。
const GLINT_SHARE: f32 = 0.04;
/// 尘埃飘出行上方的最大距离（px）：行在表体之上更远处时不画。
const RISE_REACH: f32 = 160.;
/// 删除请求等待列表移除的时限：超过即视为不会消失。
const REQUEST_TTL: Duration = Duration::from_secs(30);
/// 同时进行的扫除上限：只有视口内的删除才播放，这里兜住极端情况。
const MAX_BURSTS: usize = 64;
/// 每帧尘埃总数上限（各团分摊）。
const MAX_DUST: usize = 4000;
/// 尘埃纵向分布的半宽（占行高，中间密、向上下缘渐疏）与密度（粒 / px²）。
const DUST_HALF_BAND: f32 = 0.42;
const DUST_DENSITY: f32 = 1. / 6.;

/// 下载页表格开启删除灰飞效果（组详情等其余表格不开）。
pub(crate) fn install_delete_dissolve(
    table: &Entity<TableState<DownloadTableDelegate>>,
    cx: &mut App,
) {
    let fx = RowDissolve::new(table.read(cx).vertical_scroll_handle.clone());
    let weak_table = table.downgrade();
    let overlay = cx.new(|cx| {
        // 删除开始 / 落定时表格会 notify：借此唤醒浮层开始逐帧播放。
        cx.observe(table, |overlay: &mut DissolveOverlay, _, cx| {
            if overlay.fx.active() {
                cx.notify();
            }
        })
        .detach();
        DissolveOverlay {
            fx: fx.clone(),
            table: weak_table,
        }
    });
    table.update(cx, |table, _| {
        table.delegate_mut().dissolve = Some(Dissolve { fx, overlay });
    });
}

/// 表格代理持有的效果状态与浮层视图。
pub(super) struct Dissolve {
    pub(super) fx: RowDissolve,
    overlay: Entity<DissolveOverlay>,
}

/// 替身行：已删除任务的快照，扫除期间占住原位。
#[derive(Clone)]
pub(crate) struct GhostRow(Rc<DownloadTaskView>);

impl GhostRow {
    pub(super) fn task(&self) -> &DownloadTaskView {
        &self.0
    }
}

impl PartialEq for GhostRow {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for GhostRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("GhostRow")
            .field(&self.0.key.task_id())
            .finish()
    }
}

impl DownloadTableDelegate {
    /// 删除请求已提交：记下这些任务，并为视口内的行开始扫除。
    pub(super) fn watch_deletions(&self, task_ids: &[String]) {
        let Some(dissolve) = &self.dissolve else {
            return;
        };
        let now = Instant::now();
        dissolve.fx.note_requested(task_ids, now);
        self.rewatch_dissolve(task_ids, now);
    }

    /// 可见行重算之后：结算已落定的删除（插入替身行），并重新登记被追踪行的下标。
    pub(super) fn settle_dissolve(&mut self, old_len: usize, reshaped: bool, now: Instant) {
        let Some(dissolve) = &self.dissolve else {
            return;
        };
        let store = &self.store;
        let ghosts = dissolve.fx.settle(
            old_len,
            self.visible.len(),
            reshaped,
            |task_id| store.find_local(task_id).is_none(),
            now,
        );
        for (ix, ghost) in ghosts {
            let ix = ix.min(self.visible.len());
            self.visible.insert(ix, VisibleRow::Ghost(ghost));
        }
        self.rewatch_dissolve(&[], now);
    }

    /// 帧外推进（由浮层安排）：扫完的替身行移出可见行、换成空档，超时的扫除撤销。
    /// 返回表格是否需要重绘。
    pub(super) fn dissolve_tick(&mut self, now: Instant) -> bool {
        let Some(dissolve) = &self.dissolve else {
            return false;
        };
        let expired = dissolve.fx.tick(now);
        for &ix in expired.iter().rev() {
            if matches!(self.visible.get(ix), Some(VisibleRow::Ghost(_))) {
                self.visible.remove(ix);
            }
        }
        if !expired.is_empty() {
            self.grouped_list.metrics = None;
        }
        self.rewatch_dissolve(&[], now);
        true
    }

    fn rewatch_dissolve(&self, starting: &[String], now: Instant) {
        let Some(dissolve) = &self.dissolve else {
            return;
        };
        // 存储结构在上次重算后又变过时，可见行里的 RowId 可能已失效。
        let current = self.seen_structure == self.store.structure_generation();
        dissolve.fx.rewatch(starting, now, |watch| {
            if !current {
                return;
            }
            for (ix, row) in self.visible.iter().enumerate() {
                let (VisibleRow::Task(id) | VisibleRow::Member { id, .. }) = row else {
                    continue;
                };
                if let Some(task) = self.store.row(*id) {
                    watch(&task, ix);
                }
            }
        });
    }

    /// 本地任务行正在被扫除（不再按「正在删除」变淡，保持原样等着被抹去）。
    pub(super) fn dissolving(&self, key: &RowKey) -> bool {
        match (key, &self.dissolve) {
            (RowKey::Local(task_id), Some(dissolve)) => dissolve.fx.dissolving(task_id),
            _ => false,
        }
    }

    /// 同步行几何及「减弱动态效果」，空档收拢期间请求下一帧。
    pub(super) fn dissolve_frame(&self, window: &mut Window, cx: &App) {
        let Some(dissolve) = &self.dissolve else {
            return;
        };
        let text_scale = self.text_scale.get();
        // 行内容的右缘：选择列 + 文件名列 + 其余可见列；右侧留白不铺尘埃。
        let others: f32 = self
            .columns
            .iter()
            .filter(|column| column.visible && column.kind != DownloadColumnKind::FileName)
            .map(|column| column.kind.display_width(column.width, text_scale))
            .sum();
        let shape = RowShape {
            height: f32::from(self.prefs.density.row_height(active_theme(cx).density())),
            content: self.selection_column_width() + self.applied_file_width.get() + others,
        };
        let reduce_motion = cx.reduce_motion();
        let grouped = (self.prefs.group_by != super::ViewGroupBy::None)
            .then_some(&self.grouped_list.state)
            .cloned();
        dissolve.fx.set_frame(shape, reduce_motion);
        dissolve.fx.0.borrow_mut().grouped = grouped;
        if !reduce_motion && dissolve.fx.sliding(Instant::now()) {
            window.request_animation_frame();
        }
    }

    /// 第 `row_ix` 行因上方空档未收拢而下移的距离（px）；没有时为 `None`。
    pub(super) fn dissolve_shift(&self, row_ix: usize) -> Option<f32> {
        let offset = self
            .dissolve
            .as_ref()?
            .fx
            .row_offset(row_ix, Instant::now());
        (offset > 0.).then_some(offset)
    }

    /// 替身行：只有底色（盖住 DataTable 的悬浮色），不挂任何交互。
    pub(super) fn render_ghost_tr(&self, row_ix: usize, cx: &App) -> Stateful<Div> {
        let theme = active_theme(cx);
        div()
            .id(("download-ghost-row", row_ix))
            .h(self.prefs.density.row_height(theme.density()))
            .relative()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(theme.nested_pane(Pane::Surface)),
            )
    }

    /// 替身行的单元格：按快照画出与原行相同的内容（选择列只画文件图标），不挂交互。
    pub(super) fn render_ghost_td(
        &self,
        col_ix: usize,
        ghost: &GhostRow,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let task = ghost.task();
        if col_ix == 0 {
            let icon = task_file_icon(task, self.file_icon_size(cx), window, cx);
            return h_flex()
                .size_full()
                .justify_center()
                .child(icon)
                .into_any_element();
        }
        match self.shown_column(col_ix) {
            Some(column) => self.task_cell(column.kind, task, cx),
            None => div().into_any_element(),
        }
    }

    pub(super) fn dissolve_overlay(&self) -> Option<Entity<DissolveOverlay>> {
        self.dissolve
            .as_ref()
            .map(|dissolve| dissolve.overlay.clone())
    }
}

/// 遮罩与尘埃浮层：盖在表格之上、只画表体；播放期间逐帧重绘，不拦截指针。
pub(super) struct DissolveOverlay {
    fx: RowDissolve,
    table: WeakEntity<TableState<DownloadTableDelegate>>,
}

impl Render for DissolveOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.fx.active() && !cx.reduce_motion() {
            window.request_animation_frame();
        }
        if self.fx.tick_due(Instant::now()) {
            // 改可见行要更新表格实体：放到帧外。
            let table = self.table.clone();
            window.defer(cx, move |_, cx| {
                let Ok(()) = table.update(cx, |table, cx| {
                    if table.delegate_mut().dissolve_tick(Instant::now()) {
                        cx.notify();
                    }
                }) else {
                    // 表格已释放，没有可推进的效果。
                    return;
                };
            });
        }
        let fx = self.fx.clone();
        let palette = Palette::from_theme(cx);
        let header = table_header_height(cx);
        div().absolute().inset_0().child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let body = Bounds::from_corners(
                        point(bounds.origin.x, bounds.origin.y + header),
                        bounds.bottom_right(),
                    );
                    fx.paint(bounds, body, &palette, Instant::now(), window);
                },
            )
            .size_full(),
        )
    }
}

/// 尘埃与遮罩取色，随主题切换。
struct Palette {
    /// 尘埃统一用主题主色，每粒按自身深浅（`Dust::tone`）调透明度。
    dust: Hsla,
    /// 行底色：遮罩用它抹去前沿身后的内容（透明模式下已按内容面不透明度减淡）。
    surface: Hsla,
}

impl Palette {
    fn from_theme(cx: &App) -> Self {
        let theme = active_theme(cx);
        let colors = &theme.tokens().colors;
        Self {
            dust: colors.primary,
            surface: theme.mask(colors.surface),
        }
    }
}

/// 行的版式提示（表格每次渲染时写入）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct RowShape {
    height: f32,
    /// 行内容右缘（px，相对表格左缘）；≤ 0 表示未知，按整个表体宽。
    content: f32,
}

/// 一粒沙：落点相对行左上角，前沿经过时剥落。
#[derive(Clone, Copy)]
struct Dust {
    x: f32,
    y: f32,
    /// 剥落时刻（s，自扫除开始）与剥落后的寿命（s）。
    release: f32,
    life: f32,
    vx: f32,
    vy: f32,
    /// 气流相位：由落点决定，相邻沙粒随同一股气流成缕飘动，而不是各自乱抖。
    phase: f32,
    size: f32,
    /// 深浅 0..1：乘到主色的透明度上，沙粒有明有暗。
    tone: f32,
}

impl Dust {
    fn paint(&self, left: f32, top: f32, t: f32, palette: &Palette, window: &mut Window) {
        let age = t - self.release;
        if age <= 0. || age >= self.life {
            return;
        }
        let u = age / self.life;
        let travel = (1. - (-DRAG * age).exp()) / DRAG;
        let flow = self.phase + TURBULENCE_FREQ * age;
        let swirl = TURBULENCE * age * age.sqrt();
        let x = self.x + self.vx * travel + 0.5 * WIND * age * age + swirl * flow.sin();
        let y = self.y + self.vy * travel - 0.5 * RISE * age * age + 0.5 * swirl * flow.cos();
        // 剥落后很快显形（不在前沿处闪亮成一片）并微微一胀，随后缩小、淡出。
        let appear = (age / APPEAR).min(1.);
        let pop = (1. - age / APPEAR).max(0.);
        let fade = (1. - u) * (1. - u).sqrt();
        let side = self.size * (0.35 + 0.65 * (1. - u)) * (1. + 0.25 * pop);
        let alpha = self.tone * appear * appear * (3. - 2. * appear) * fade;
        let color = palette.dust;
        window.paint_quad(
            fill(
                Bounds::new(
                    point(px(left + x - side * 0.5), px(top + y - side * 0.5)),
                    size(px(side), px(side)),
                ),
                color.opacity(color.a * alpha),
            )
            .corner_radii(px(side * 0.5)),
        );
    }
}

/// 一行的扫除：参差前沿、尘埃与它们的时钟。
struct Cloud {
    start: Instant,
    seed: u64,
    /// 首次绘制时按行宽定下；之前为 0。
    width: f32,
    sweep: f32,
    /// 前沿参差的两组相位与频率。
    jag: [f32; 4],
    dust: Vec<Dust>,
}

impl Cloud {
    fn new(start: Instant, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        Self {
            start,
            seed,
            width: 0.,
            sweep: 0.,
            jag: [
                rng.range(0., TAU),
                rng.range(0., TAU),
                rng.range(0.12, 0.3),
                rng.range(0.5, 1.1),
            ],
            dust: Vec::new(),
        }
    }

    /// 扫过整行的时长；尚未绘制（不知行宽）时取上限。
    fn sweep(&self) -> f32 {
        if self.sweep > 0. {
            self.sweep
        } else {
            SWEEP_MAX
        }
    }

    /// 前沿在行内高度 `y` 处的参差落后量（0..=JAG）。
    fn lag(&self, y: f32) -> f32 {
        let [p1, p2, f1, f2] = self.jag;
        JAG * (0.5 + 0.3 * (y * f1 + p1).sin() + 0.2 * (y * f2 + p2).sin())
    }

    /// `t` 时刻前沿在高度 `y` 处的 x（相对行左缘）：0 时刻全在左缘之外，扫完时全过右缘。
    fn front(&self, t: f32, y: f32) -> f32 {
        t / self.sweep() * (self.width + JAG) - self.lag(y)
    }

    /// 前沿经过 `(x, y)` 的时刻：与 [`Self::front`] 互逆，墨迹恰在被抹去时剥落。
    fn release(&self, x: f32, y: f32) -> f32 {
        self.sweep() * (x + self.lag(y)) / (self.width + JAG)
    }

    fn swept(&self, t: f32) -> bool {
        t >= self.sweep()
    }

    fn done(&self, t: f32) -> bool {
        t >= self.sweep() + LIFE_MAX
    }

    /// 首次绘制时按行宽定下扫过时长并散布尘埃；超出 `budget` 时等比稀释。
    fn ensure(&mut self, shape: RowShape, width: f32, budget: usize) {
        let width = if shape.content > 0. {
            shape.content.min(width)
        } else {
            width
        };
        if self.width > 0. || shape.height <= 0. || width <= 0. {
            return;
        }
        self.width = width;
        self.sweep = (width / SWEEP_SPEED).clamp(SWEEP_MIN, SWEEP_MAX);
        let mut rng = Rng::new(self.seed.rotate_left(17));
        // 整行连成一片：尘埃铺满行宽，纵向中间密、上下缘渐疏；再按低频起伏筛一遍，
        // 疏密成团而不是均匀的噪点。
        let mid = shape.height * 0.5;
        let half = shape.height * DUST_HALF_BAND;
        let expected = width * half * DUST_DENSITY;
        if expected <= 0. || budget == 0 {
            return;
        }
        let count = expected.min(budget as f32).round() as usize;
        let clump = [rng.range(0., TAU), rng.range(0., TAU), rng.range(0., TAU)];
        let mut dust = Vec::with_capacity(count);
        let mut attempts = count * 4;
        while dust.len() < count && attempts > 0 {
            attempts -= 1;
            let x = rng.range(0., width);
            let y = mid + half * (rng.unit() + rng.unit() - 1.);
            let [a, b, c] = clump;
            let density = 0.5
                + 0.3 * (x * 0.021 + a).sin() * (y * 0.23 + b).sin()
                + 0.2 * (x * 0.067 + y * 0.09 + c).sin();
            if rng.unit() > 0.2 + 0.8 * density {
                continue;
            }
            let glint = rng.unit() < GLINT_SHARE;
            dust.push(Dust {
                x,
                y,
                release: self.release(x, y),
                life: rng.range(LIFE_MIN, LIFE_MAX),
                // 以上飘为主、左右对称散开：不往右堆，前沿处不会越积越浓。
                vx: rng.range(-80., 110.),
                vy: rng.range(-200., -20.),
                phase: x * 0.045 + y * 0.12 + a,
                size: if glint {
                    rng.range(1.8, 2.4)
                } else {
                    rng.range(0.8, 1.6)
                },
                tone: if glint { 0.9 } else { rng.range(0.3, 0.8) },
            });
        }
        self.dust = dust;
    }

    /// 用行底色抹去前沿身后的内容。
    fn paint_mask(
        &self,
        left: f32,
        top: f32,
        height: f32,
        t: f32,
        color: Hsla,
        window: &mut Window,
    ) {
        if self.width <= 0. {
            return;
        }
        if self.swept(t) {
            window.paint_quad(fill(
                Bounds::new(point(px(left), px(top)), size(px(self.width), px(height))),
                color,
            ));
            return;
        }
        let mut y = 0.;
        while y < height {
            let strip = MASK_STRIP.min(height - y);
            let reach = self.front(t, y + strip * 0.5).min(self.width);
            if reach > 0. {
                window.paint_quad(fill(
                    Bounds::new(point(px(left), px(top + y)), size(px(reach), px(strip))),
                    color,
                ));
            }
            y += MASK_STRIP;
        }
    }

    fn paint_dust(
        &self,
        left: f32,
        top: f32,
        now: Instant,
        palette: &Palette,
        window: &mut Window,
    ) {
        let t = elapsed(now, self.start);
        for dust in &self.dust {
            dust.paint(left, top, t, palette, window);
        }
    }
}

/// 正在扫除的行：任务仍在存储里（原行），或已删除、以替身行占位。
struct Burst {
    task_id: String,
    snapshot: Rc<DownloadTaskView>,
    /// 在可见行中的下标（原行或替身行）。
    ix: usize,
    ghost: bool,
    /// 本次重新登记时是否还在可见行里（仅原行）。
    seen: bool,
    cloud: Cloud,
}

/// 替身行移出后留下的空档。
struct Gap {
    /// 空档位于第 `pos` 行（当前可见行下标）之上。
    pos: usize,
    closing: Instant,
    cloud: Cloud,
}

impl Gap {
    fn finished(&self, now: Instant) -> bool {
        self.cloud.done(elapsed(now, self.cloud.start))
            && elapsed(now, self.closing) >= SLIDE_DELAY + SLIDE_DURATION
    }

    /// 尚未收拢的高度（px）。
    fn open(&self, height: f32, now: Instant) -> f32 {
        height * (1. - closed(elapsed(now, self.closing)))
    }
}

fn elapsed(now: Instant, start: Instant) -> f32 {
    now.saturating_duration_since(start).as_secs_f32()
}

/// 空档已收拢的比例 0..1：先停 [`SLIDE_DELAY`]，再缓入缓出收拢。
fn closed(t: f32) -> f32 {
    let x = ((t - SLIDE_DELAY) / SLIDE_DURATION).clamp(0., 1.);
    if x < 0.5 {
        4. * x * x * x
    } else {
        1. - (2. - 2. * x).powi(3) / 2.
    }
}

/// 移除 `removed`（旧下标，升序）各行后换算空档：已有空档按其上方移除的行数上移；
/// `spawn(新下标)` 依次为每个移除的行决定是否留下新空档，位于被删行之上（含紧贴其上）
/// 的已有空档排在它前面，结果保持自上而下。
fn remap_gaps(
    gaps: Vec<Gap>,
    removed: &[usize],
    mut spawn: impl FnMut(usize) -> Option<Gap>,
) -> Vec<Gap> {
    let shift = |pos: usize| pos - removed.partition_point(|&row| row < pos);
    let mut old = gaps.into_iter().peekable();
    let mut out = Vec::with_capacity(old.len() + removed.len());
    for (above, &row) in removed.iter().enumerate() {
        while let Some(mut gap) = old.next_if(|gap| gap.pos <= row) {
            gap.pos = shift(gap.pos);
            out.push(gap);
        }
        out.extend(spawn(row - above));
    }
    out.extend(old.map(|mut gap| {
        gap.pos = shift(gap.pos);
        gap
    }));
    out
}

/// 当前下标 `row` 之上未收拢空档的总高度（px）。
fn offset_above(gaps: &[Gap], row: usize, height: f32, now: Instant) -> f32 {
    gaps.iter()
        .take_while(|gap| gap.pos <= row)
        .map(|gap| gap.open(height, now))
        .sum()
}

/// 效果状态：表格代理与浮层共享。
#[derive(Clone)]
pub(super) struct RowDissolve(Rc<RefCell<State>>);

struct State {
    scroll: UniformListScrollHandle,
    grouped: Option<gpui::ListState>,
    /// 本客户端请求删除、尚未从存储消失的任务 → 请求时刻。
    requested: HashMap<String, Instant>,
    /// `requested` 中当前可见的任务及其可见下标。
    watched: Vec<(String, usize)>,
    bursts: Vec<Burst>,
    /// 收拢中的空档，自上而下（`pos` 不减）。
    gaps: Vec<Gap>,
    shape: RowShape,
    reduce_motion: bool,
    next_seed: u64,
}

impl State {
    /// 视口内（含上下各一行）的可见行下标；表格尚未布局时为 `None`（不限）。
    fn viewport_rows(&self) -> Option<Range<usize>> {
        let height = self.shape.height;
        let scroll = self.scroll.0.borrow();
        let viewport = f32::from(scroll.last_item_size?.item.height);
        if height <= 0. {
            return None;
        }
        let top = -f32::from(scroll.base_handle.offset().y);
        let first = (top / height).floor() as usize;
        let last = ((top + viewport) / height).ceil() as usize;
        Some(first.saturating_sub(1)..last + 1)
    }

    fn clear(&mut self) {
        self.bursts.clear();
        self.gaps.clear();
    }
}

impl RowDissolve {
    fn new(scroll: UniformListScrollHandle) -> Self {
        Self(Rc::new(RefCell::new(State {
            scroll,
            grouped: None,
            requested: HashMap::new(),
            watched: Vec::new(),
            bursts: Vec::new(),
            gaps: Vec::new(),
            shape: RowShape::default(),
            reduce_motion: false,
            next_seed: 0x5EED,
        })))
    }

    fn note_requested(&self, task_ids: &[String], now: Instant) {
        let mut state = self.0.borrow_mut();
        for task_id in task_ids {
            state.requested.insert(task_id.clone(), now);
        }
    }

    /// 重新登记被追踪任务的可见下标：`visit` 把每个可见任务行（任务, 下标）交给回调。
    /// `starting` 中的任务若在视口内且尚未扫除，从 `now` 开始扫除；原行已不可见的扫除
    /// 随之放弃。
    fn rewatch(
        &self,
        starting: &[String],
        now: Instant,
        visit: impl FnOnce(&mut dyn FnMut(&DownloadTaskView, usize)),
    ) {
        let mut state = self.0.borrow_mut();
        let state = &mut *state;
        state.watched.clear();
        for burst in &mut state.bursts {
            burst.seen = burst.ghost;
        }
        let view = state.viewport_rows();
        let grouped = state
            .grouped
            .as_ref()
            .map(|list| (list, list.viewport_bounds()));
        let allowed = !state.reduce_motion;
        if !state.requested.is_empty() {
            visit(&mut |task, ix| {
                let RowKey::Local(task_id) = &task.key else {
                    return;
                };
                if !state.requested.contains_key(task_id) {
                    return;
                }
                state.watched.push((task_id.clone(), ix));
                if let Some(burst) = state
                    .bursts
                    .iter_mut()
                    .find(|burst| !burst.ghost && burst.task_id == *task_id)
                {
                    burst.ix = ix;
                    burst.seen = true;
                } else if allowed
                    && state.bursts.len() < MAX_BURSTS
                    && starting.contains(task_id)
                    && if let Some((list, viewport)) = grouped {
                        list.bounds_for_item(ix).is_some_and(|bounds| {
                            bounds.top() < viewport.bottom() + px(state.shape.height)
                                && bounds.bottom() > viewport.top() - px(state.shape.height)
                        })
                    } else {
                        view.as_ref().is_none_or(|view| view.contains(&ix))
                    }
                {
                    state.next_seed = state.next_seed.wrapping_add(0x9E37_79B9);
                    state.bursts.push(Burst {
                        task_id: task_id.clone(),
                        snapshot: Rc::new(task.clone()),
                        ix,
                        ghost: false,
                        seen: true,
                        cloud: Cloud::new(now, state.next_seed),
                    });
                }
            });
        }
        state.bursts.retain(|burst| burst.seen);
    }

    /// 可见行重算之后调用：`old_len` 为重算前的行数（含替身行），`fresh_len` 为新算出的
    /// 行数（不含替身行），`reshaped` 表示视图参数变了。被追踪的任务已从存储消失即删除
    /// 落定：正在扫除的变成替身行，其余直接消失。返回要插入的替身行（新下标升序）。
    fn settle(
        &self,
        old_len: usize,
        fresh_len: usize,
        reshaped: bool,
        gone: impl Fn(&str) -> bool,
        now: Instant,
    ) -> Vec<(usize, GhostRow)> {
        let mut state = self.0.borrow_mut();
        let state = &mut *state;
        let removed: Vec<(String, usize)> = state
            .watched
            .iter()
            .filter(|(task_id, _)| gone(task_id))
            .cloned()
            .collect();
        state.requested.retain(|task_id, at| {
            !gone(task_id) && now.saturating_duration_since(*at) < REQUEST_TTL
        });
        state.gaps.retain(|gap| !gap.finished(now));
        let ghosts = state.bursts.iter().filter(|burst| burst.ghost).count();
        if reshaped || state.reduce_motion || fresh_len + ghosts + removed.len() != old_len {
            state.clear();
            return Vec::new();
        }
        let mut vanished = Vec::new();
        for (task_id, ix) in removed {
            match state
                .bursts
                .iter_mut()
                .find(|burst| !burst.ghost && burst.task_id == task_id)
            {
                Some(burst) => {
                    burst.ghost = true;
                    burst.ix = ix;
                }
                None => vanished.push(ix),
            }
        }
        vanished.sort_unstable();
        let shift = |pos: usize| pos - vanished.partition_point(|&row| row < pos);
        let mut inserts: Vec<(usize, GhostRow)> = state
            .bursts
            .iter_mut()
            .filter(|burst| burst.ghost)
            .map(|burst| {
                burst.ix = shift(burst.ix);
                (burst.ix, GhostRow(Rc::clone(&burst.snapshot)))
            })
            .collect();
        inserts.sort_unstable_by_key(|(ix, _)| *ix);
        if !vanished.is_empty() {
            state.gaps = remap_gaps(mem::take(&mut state.gaps), &vanished, |_| None);
        }
        inserts
    }

    /// 是否有到期要交给表格处理的扫除（替身行扫完 / 原行超时）。
    fn tick_due(&self, now: Instant) -> bool {
        self.0.borrow().bursts.iter().any(|burst| {
            let t = elapsed(now, burst.cloud.start);
            if burst.ghost {
                t >= burst.cloud.sweep() + GHOST_HOLD
            } else {
                t >= ROW_HOLD
            }
        })
    }

    /// 撤销超时的原行扫除；扫完的替身行换成空档。返回要移出可见行的替身行下标（升序）。
    fn tick(&self, now: Instant) -> Vec<usize> {
        let mut state = self.0.borrow_mut();
        let state = &mut *state;
        state
            .bursts
            .retain(|burst| burst.ghost || elapsed(now, burst.cloud.start) < ROW_HOLD);
        let (mut due, rest): (Vec<Burst>, Vec<Burst>) =
            mem::take(&mut state.bursts).into_iter().partition(|burst| {
                burst.ghost && elapsed(now, burst.cloud.start) >= burst.cloud.sweep() + GHOST_HOLD
            });
        due.sort_unstable_by_key(|burst| burst.ix);
        let expired: Vec<usize> = due.iter().map(|burst| burst.ix).collect();
        state.bursts = rest;
        for burst in &mut state.bursts {
            burst.ix -= expired.partition_point(|&row| row < burst.ix);
        }
        let mut clouds = due.into_iter().map(|burst| burst.cloud);
        state.gaps = remap_gaps(mem::take(&mut state.gaps), &expired, |pos| {
            clouds.next().map(|cloud| Gap {
                pos,
                closing: now,
                cloud,
            })
        });
        expired
    }

    fn dissolving(&self, task_id: &str) -> bool {
        self.0
            .borrow()
            .bursts
            .iter()
            .any(|burst| burst.task_id == task_id)
    }

    fn set_frame(&self, shape: RowShape, reduce_motion: bool) {
        let mut state = self.0.borrow_mut();
        state.shape = shape;
        state.reduce_motion = reduce_motion;
    }

    /// 第 `row` 行（当前可见行下标）因上方未收拢的空档而下移的距离（px）。
    fn row_offset(&self, row: usize, now: Instant) -> f32 {
        let state = self.0.borrow();
        if state.reduce_motion {
            return 0.;
        }
        offset_above(&state.gaps, row, state.shape.height, now)
    }

    /// 是否有空档尚未收拢完。
    fn sliding(&self, now: Instant) -> bool {
        self.0
            .borrow()
            .gaps
            .iter()
            .any(|gap| elapsed(now, gap.closing) < SLIDE_DELAY + SLIDE_DURATION)
    }

    fn active(&self) -> bool {
        let state = self.0.borrow();
        !state.bursts.is_empty() || !state.gaps.is_empty()
    }

    /// 画遮罩与尘埃（窗口坐标）：遮罩只画在表体 `body`（表头之下）内，尘埃可飘出表体、
    /// 越过表头，只裁到整个浮层 `area`，不会在表头下缘被齐刷刷切断。
    fn paint(
        &self,
        area: Bounds<Pixels>,
        body: Bounds<Pixels>,
        palette: &Palette,
        now: Instant,
        window: &mut Window,
    ) {
        let mut state = self.0.borrow_mut();
        let state = &mut *state;
        state.gaps.retain(|gap| !gap.finished(now));
        if state.reduce_motion || (state.bursts.is_empty() && state.gaps.is_empty()) {
            return;
        }
        let shape = state.shape;
        let height = shape.height;
        let width = f32::from(body.size.width);
        let budget = MAX_DUST / (state.bursts.len() + state.gaps.len());
        let left = f32::from(body.origin.x);
        let (body_top, body_bottom) = (f32::from(body.origin.y), f32::from(body.bottom()));
        let origin = body_top + f32::from(state.scroll.0.borrow().base_handle.offset().y);
        let row_top = |ix| match &state.grouped {
            Some(list) => list
                .bounds_for_item(ix)
                .map(|bounds| f32::from(bounds.top())),
            None => Some(origin + ix as f32 * height),
        };
        let shown = |top: f32| top < body_bottom && top + height + RISE_REACH > body_top;
        let (bursts, gaps) = (&mut state.bursts, &mut state.gaps);
        window.with_content_mask(Some(ContentMask { bounds: body }), |window| {
            for burst in bursts.iter_mut() {
                let Some(top) = row_top(burst.ix) else {
                    continue;
                };
                let top = top + offset_above(gaps, burst.ix, height, now);
                if !shown(top) {
                    continue;
                }
                burst.cloud.ensure(shape, width, budget);
                let t = elapsed(now, burst.cloud.start);
                burst
                    .cloud
                    .paint_mask(left, top, height, t, palette.surface, window);
            }
        });
        // 遮罩全部画完再画尘埃：飞到相邻扫除行上的沙不被它的遮罩盖住。
        window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
            for burst in bursts.iter() {
                let Some(top) = row_top(burst.ix) else {
                    continue;
                };
                let top = top + offset_above(gaps, burst.ix, height, now);
                if shown(top) {
                    burst.cloud.paint_dust(left, top, now, palette, window);
                }
            }
            let mut above = 0.;
            for gap in gaps.iter_mut() {
                let top = row_top(gap.pos).or_else(|| {
                    let list = state.grouped.as_ref()?;
                    if gap.pos != list.item_count() {
                        return None;
                    }
                    list.bounds_for_item(gap.pos.checked_sub(1)?)
                        .map(|bounds| f32::from(bounds.bottom()))
                });
                let offset = above;
                above += gap.open(height, now);
                let Some(top) = top else { continue };
                let top = top + offset;
                if !shown(top) {
                    continue;
                }
                gap.cloud.ensure(shape, width, budget);
                gap.cloud.paint_dust(left, top, now, palette, window);
            }
        });
    }

    /// 测试：把所有扫除与空档的时钟起点挪到 `start`（远未来 = 定格在起点，过去 = 已结束）。
    #[cfg(test)]
    pub(super) fn restart_for_test(&self, start: Instant) {
        let mut state = self.0.borrow_mut();
        for burst in &mut state.bursts {
            burst.cloud.start = start;
        }
        for gap in &mut state.gaps {
            gap.closing = start;
            gap.cloud.start = start;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        time::{Duration, Instant},
    };

    use gpui::UniformListScrollHandle;

    use super::{
        Cloud, Gap, JAG, ROW_HOLD, RowDissolve, RowShape, SLIDE_DELAY, SLIDE_DURATION, remap_gaps,
    };
    use crate::model::DownloadTaskView;

    fn task(task_id: &str) -> DownloadTaskView {
        let dto = serde_json::from_value::<fluxdown_protocol::TaskDto>(serde_json::json!({
            "taskId": task_id,
            "url": "https://example.com/file",
            "fileName": format!("{task_id}.bin"),
            "saveDir": "/tmp",
            "status": 3,
            "downloadedBytes": 0,
            "totalBytes": 1,
            "errorMessage": "",
            "createdAt": "1",
            "proxyUrl": "",
            "queueId": "main",
            "checksum": ""
        }))
        .expect("task");
        DownloadTaskView::local(&dto, None, false)
    }

    fn fx() -> RowDissolve {
        let fx = RowDissolve::new(UniformListScrollHandle::new());
        fx.set_frame(
            RowShape {
                height: 10.,
                content: 0.,
            },
            false,
        );
        fx
    }

    /// 可见行 = `rows`（任务 id），对其中 `starting` 开始扫除。
    fn watch(fx: &RowDissolve, rows: &[DownloadTaskView], starting: &[&str], now: Instant) {
        let starting: Vec<String> = starting.iter().map(|id| (*id).to_owned()).collect();
        fx.rewatch(&starting, now, |watch| {
            for (ix, task) in rows.iter().enumerate() {
                watch(task, ix);
            }
        });
    }

    fn gap(pos: usize) -> Gap {
        let now = Instant::now();
        Gap {
            pos,
            closing: now,
            cloud: Cloud::new(now, pos as u64),
        }
    }

    #[test]
    fn remapped_gaps_stay_top_down_and_follow_removals_above() {
        // 已有空档在 1、3 之上；再移除旧下标 0 与 5。
        let spawned = |pos| Some(gap(100 + pos));
        let gaps = remap_gaps(vec![gap(1), gap(3)], &[0, 5], spawned);
        let positions: Vec<usize> = gaps.iter().map(|gap| gap.pos).collect();
        // 新空档 0（来自旧 0）在旧空档 1→0 之前；旧 3→2；新空档 5→4。
        assert_eq!(positions, [100, 0, 2, 104]);
        let gaps = remap_gaps(vec![gap(2)], &[2], |_| None);
        assert_eq!(gaps.first().map(|gap| gap.pos), Some(2));
    }

    #[test]
    fn deleted_row_turns_into_a_ghost_then_a_closing_gap() {
        let fx = fx();
        let t0 = Instant::now();
        let rows = ["x0", "a", "x2", "x3"].map(task);
        fx.note_requested(&["a".to_owned()], t0);
        watch(&fx, &rows, &["a"], t0);
        assert!(fx.dissolving("a"));

        // 删除落定：替身行插回原位，行数不变，下方的行不动。
        let gone = HashSet::from(["a"]);
        let ghosts = fx.settle(4, 3, false, |id| gone.contains(id), t0);
        assert_eq!(ghosts.iter().map(|(ix, _)| *ix).collect::<Vec<_>>(), [1]);
        assert_eq!(fx.row_offset(2, t0), 0.);

        // 扫完：替身行移出，留下空档，下方的行先停在原位再收拢。
        let swept = t0 + Duration::from_secs(1);
        assert!(fx.tick_due(swept));
        assert_eq!(fx.tick(swept), [1]);
        assert!(!fx.dissolving("a"));
        assert_eq!(fx.row_offset(0, swept), 0.);
        assert_eq!(fx.row_offset(1, swept), 10.);
        assert!(fx.sliding(swept));
        let half = swept + Duration::from_secs_f32(SLIDE_DELAY + SLIDE_DURATION * 0.5);
        let partial = fx.row_offset(1, half);
        assert!(partial > 0. && partial < 10., "{partial}");
        let closed = swept + Duration::from_secs_f32(SLIDE_DELAY + SLIDE_DURATION);
        assert_eq!(fx.row_offset(1, closed), 0.);
        assert!(!fx.sliding(closed));
    }

    #[test]
    fn ghosts_keep_their_place_when_other_rows_vanish() {
        let fx = fx();
        let t0 = Instant::now();
        let rows = ["x0", "a", "b", "x3"].map(task);
        fx.note_requested(&["a".to_owned(), "b".to_owned()], t0);
        // 只有 a 在扫除（b 超出上限 / 视口时同理）：b 落定后直接消失。
        watch(&fx, &rows, &["a"], t0);
        let gone = HashSet::from(["a", "b"]);
        let ghosts = fx.settle(4, 2, false, |id| gone.contains(id), t0);
        // x0 [a] x3：替身在 1。
        assert_eq!(ghosts.iter().map(|(ix, _)| *ix).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn unfinished_deletion_is_undone_after_the_hold() {
        let fx = fx();
        let t0 = Instant::now();
        let rows = ["a", "x1"].map(task);
        fx.note_requested(&["a".to_owned()], t0);
        watch(&fx, &rows, &["a"], t0);
        let late = t0 + Duration::from_secs_f32(ROW_HOLD + 0.1);
        assert!(fx.tick_due(late));
        assert!(fx.tick(late).is_empty());
        assert!(!fx.dissolving("a"));
    }

    #[test]
    fn unexplained_row_changes_and_reshapes_drop_the_effect() {
        let fx = fx();
        let t0 = Instant::now();
        let rows = ["a", "b", "x2"].map(task);
        fx.note_requested(&["a".to_owned(), "b".to_owned()], t0);
        watch(&fx, &rows, &["a", "b"], t0);
        // a 落定的同时插入了一行：行数对不上，全部放弃。
        let gone = HashSet::from(["a"]);
        assert!(
            fx.settle(3, 3, false, |id| gone.contains(id), t0)
                .is_empty()
        );
        assert!(!fx.active());

        let rows = ["b", "x2"].map(task);
        watch(&fx, &rows, &["b"], t0);
        assert!(fx.dissolving("b"));
        let none = HashSet::<&str>::new();
        assert!(fx.settle(2, 2, true, |id| none.contains(id), t0).is_empty());
        assert!(!fx.active());
    }

    #[test]
    fn removals_not_requested_here_do_not_dissolve() {
        let fx = fx();
        let t0 = Instant::now();
        let rows = ["z", "x1"].map(task);
        watch(&fx, &rows, &["z"], t0);
        assert!(!fx.active());
    }

    #[test]
    fn front_and_release_agree_so_ink_breaks_off_as_it_is_erased() {
        let mut cloud = Cloud::new(Instant::now(), 9);
        cloud.ensure(
            RowShape {
                height: 40.,
                content: 0.,
            },
            1200.,
            usize::MAX,
        );
        assert!(cloud.dust.len() > 500, "{}", cloud.dust.len());
        for dust in cloud.dust.iter().take(200) {
            let front = cloud.front(dust.release, dust.y);
            assert!((front - dust.x).abs() < 1e-2, "{front} vs {}", dust.x);
        }
        // 起点前沿全在行外，扫完全过右缘。
        assert!((0..40).all(|y| cloud.front(0., y as f32) <= 0.));
        assert!((0..40).all(|y| cloud.front(cloud.sweep(), y as f32) >= cloud.width));
        assert!(cloud.lag(3.) <= JAG);

        let mut diluted = Cloud::new(Instant::now(), 9);
        diluted.ensure(
            RowShape {
                height: 40.,
                content: 0.,
            },
            1200.,
            150,
        );
        assert!(
            (75..=200).contains(&diluted.dust.len()),
            "{}",
            diluted.dust.len()
        );

        // 行内容只到 700px：尘埃与前沿都止于内容右缘，右侧留白不铺沙。
        let mut narrow = Cloud::new(Instant::now(), 9);
        narrow.ensure(
            RowShape {
                height: 40.,
                content: 700.,
            },
            1200.,
            usize::MAX,
        );
        assert_eq!(narrow.width, 700.);
        assert!(narrow.dust.iter().all(|dust| dust.x < 700.));
    }
}
