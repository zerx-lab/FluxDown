//! 删除任务的「灰飞」效果（参考 Telegram 删除消息）。
//!
//! 本客户端发起删除的任务行离开列表时，原位变成一片主题色尘埃（图标取主色，文件名取
//! 正文色，其余文字取次要色），自左向右逐粒剥落、上飘、淡出；行位先空着，稍后下方各行
//! 才缓缓上移补位，而不是瞬间顶上来让尘埃压在下一行上。
//!
//! 数据流：`begin_delete` 记下请求删除的任务，代理每次重算可见行后登记它们的可见下标；
//! 重算时已从存储消失的这些任务即删除落定，按旧下标登记空档（[`Gap`]）。表格渲染行时
//! 按空档给下方各行加纵向偏移（`render_tr`），空档收拢期间由 `render_header`（每次表格
//! 渲染恰调用一次）请求下一帧；尘埃由独立的 [`DissolveOverlay`] 视图画在表体之上，
//! 只在播放期间逐帧重绘，不牵动下载页。
//!
//! 只为视口内（含上下各一行）的删除播放：视口外没人看见，补位也不必动画。行数变化不能
//! 由这次删除解释（同时有新任务插入、分桶头消失）或视图参数变了时，放弃进行中的补位，
//! 行直接落位。系统「减弱动态效果」时不播放。

use std::{
    cell::RefCell,
    collections::HashMap,
    f32::consts::TAU,
    mem,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use fluxdown_ui_theme::active_theme;
use gpui::{
    App, AppContext as _, Bounds, ContentMask, Context, Entity, Hsla, IntoElement,
    ParentElement as _, Pixels, Render, Styled as _, UniformListScrollHandle, Window, canvas, div,
    fill, point, px, size,
};
use gpui_component::table::TableState;

use super::{
    CELL_PADDING_X, DownloadTableDelegate, PENDING_DELETE_OPACITY, TABLE_TRAILING_GUTTER,
    VisibleRow, file_icon_size_for, table_header_height,
};
use crate::{
    components::particle_ring::Rng,
    model::{RowKey, view_prefs::ViewDensity},
};

/// 剥落前沿自左向右扫过整行的时长（s）。
const SWEEP: f32 = 0.3;
/// 每粒剥落时刻的随机推后（s）。
const RELEASE_JITTER: f32 = 0.06;
/// 剥落后的寿命（s）。
const LIFE_MIN: f32 = 0.32;
const LIFE_MAX: f32 = 0.58;
/// 空档保持多久后下方各行开始上移（s），及上移时长：尘埃先飘离，行再补位。
const SLIDE_DELAY: f32 = 0.26;
const SLIDE_DURATION: f32 = 0.42;
/// 一个空档从登记到尘埃散尽的时长（s）；上移在此之前已结束。
const EFFECT_SECONDS: f32 = SWEEP + RELEASE_JITTER + LIFE_MAX;
const _: () = assert!(EFFECT_SECONDS >= SLIDE_DELAY + SLIDE_DURATION);
/// 剥落前尘埃的不透明度：与正在删除（变淡）的行一致，删除落定时不闪亮。
const GHOST_ALPHA: f32 = PENDING_DELETE_OPACITY;
/// 剥落后亮起到满不透明度的时长（s），之后随寿命淡出。
const FLARE: f32 = 0.08;
/// 上飘 / 向右漂移的加速度（px/s²）与横向摆动幅度（px/s）、角频率（rad/s）。
const RISE: f32 = 120.;
const DRIFT: f32 = 40.;
const WOBBLE: f32 = 14.;
const WOBBLE_FREQ: f32 = 9.;
/// 尘埃飘出空档上方的最大距离（px）：空档在表体之上更远处时不画。
const RISE_REACH: f32 = 80.;
/// 删除请求等待列表移除的时限：超过即视为不会消失（失败 / 取消）。
const REQUEST_TTL: Duration = Duration::from_secs(30);
/// 同时进行的空档上限：只有视口内的删除才登记，这里兜住极端情况。
const MAX_GAPS: usize = 64;
/// 每帧尘埃总数上限（各空档分摊）。
const MAX_DUST: usize = 4000;
/// 主列多行文字的行距（占行高）。
const LINE_PITCH: f32 = 0.24;
/// 各区域的尘埃密度（粒 / px²）。
const ICON_DENSITY: f32 = 1. / 5.;
const BAR_DENSITY: f32 = 1. / 4.;

/// 下载页表格开启删除灰飞效果（组详情等其余表格不开）。
pub(crate) fn install_delete_dissolve(
    table: &Entity<TableState<DownloadTableDelegate>>,
    cx: &mut App,
) {
    let fx = RowDissolve::new(table.read(cx).vertical_scroll_handle.clone());
    let overlay = cx.new(|cx| {
        // 删除落定后表格会 notify：借此唤醒浮层开始逐帧播放。
        cx.observe(table, |overlay: &mut DissolveOverlay, _, cx| {
            if overlay.fx.active() {
                cx.notify();
            }
        })
        .detach();
        DissolveOverlay { fx: fx.clone() }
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

impl DownloadTableDelegate {
    /// 删除请求已提交：记下这些任务，删除落定时为仍在视口内的行播放。
    pub(super) fn watch_deletions(&self, task_ids: &[String]) {
        let Some(dissolve) = &self.dissolve else {
            return;
        };
        dissolve.fx.note_requested(task_ids, Instant::now());
        self.rewatch_dissolve();
    }

    /// 可见行重算之后：结算已落定的删除，并重新登记被追踪行的下标。
    pub(super) fn settle_dissolve(&self, old_len: usize, reshaped: bool, now: Instant) {
        let Some(dissolve) = &self.dissolve else {
            return;
        };
        let store = &self.store;
        dissolve.fx.settle(
            old_len,
            self.visible.len(),
            reshaped,
            |task_id| store.find_local(task_id).is_none(),
            now,
        );
        self.rewatch_dissolve();
    }

    fn rewatch_dissolve(&self) {
        let Some(dissolve) = &self.dissolve else {
            return;
        };
        // 存储结构在上次重算后又变过时，可见行里的 RowId 可能已失效。
        let current = self.seen_structure == self.store.structure_generation();
        dissolve.fx.rewatch(|watch| {
            if !current {
                return;
            }
            for (ix, row) in self.visible.iter().enumerate() {
                let (VisibleRow::Task(id) | VisibleRow::Member { id, .. }) = row else {
                    continue;
                };
                if let Some(task) = self.store.row(*id)
                    && let RowKey::Local(task_id) = &task.key
                {
                    watch(task_id, ix);
                }
            }
        });
    }

    /// 每次表格渲染调用一次（`render_header`）：同步行版式与「减弱动态效果」，
    /// 空档收拢期间请求下一帧。
    pub(super) fn dissolve_frame(&self, window: &mut Window, cx: &App) {
        let Some(dissolve) = &self.dissolve else {
            return;
        };
        let density = self.prefs.density;
        let selection = self.selection_column_width();
        let shape = RowShape {
            height: f32::from(density.row_height(active_theme(cx).density())),
            icon_center: selection * 0.5,
            icon_size: file_icon_size_for(density, self.icon_base.get()),
            name_start: selection + CELL_PADDING_X,
            name_end: selection + self.applied_file_width.get() - CELL_PADDING_X,
            lines: match density {
                ViewDensity::Compact => 1,
                ViewDensity::Comfortable => 2,
                ViewDensity::Relaxed => 3,
            },
        };
        let reduce_motion = cx.reduce_motion();
        dissolve.fx.set_frame(shape, reduce_motion);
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

    pub(super) fn dissolve_overlay(&self) -> Option<Entity<DissolveOverlay>> {
        self.dissolve
            .as_ref()
            .map(|dissolve| dissolve.overlay.clone())
    }
}

/// 尘埃浮层：盖在表格之上、只画表体；播放期间逐帧重绘，不拦截指针。
pub(super) struct DissolveOverlay {
    fx: RowDissolve,
}

impl Render for DissolveOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.fx.active() && !cx.reduce_motion() {
            window.request_animation_frame();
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
                    fx.paint(body, &palette, Instant::now(), window);
                },
            )
            .size_full(),
        )
    }
}

/// 尘埃取色，随主题切换。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ink {
    Text,
    Muted,
    Primary,
}

struct Palette {
    text: Hsla,
    muted: Hsla,
    primary: Hsla,
}

impl Palette {
    fn from_theme(cx: &App) -> Self {
        let colors = &active_theme(cx).tokens().colors;
        Self {
            text: colors.surface_foreground,
            muted: colors.muted_foreground,
            primary: colors.primary,
        }
    }

    fn color(&self, ink: Ink) -> Hsla {
        match ink {
            Ink::Text => self.text,
            Ink::Muted => self.muted,
            Ink::Primary => self.primary,
        }
    }
}

/// 行的版式提示（表格每次渲染时写入），尘埃按它摆成行的样子。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct RowShape {
    height: f32,
    /// 选择列里文件图标的中心 x 与边长。
    icon_center: f32,
    icon_size: f32,
    /// 文件名列文字区左右缘。
    name_start: f32,
    name_end: f32,
    /// 主列文字行数（紧凑 1 / 舒适 2 / 宽松 3）。
    lines: u8,
}

/// 一粒尘埃：落点相对空档左上角，剥落后按初速度上飘、摆动、缩小、淡出。
#[derive(Clone, Copy)]
struct Dust {
    x: f32,
    y: f32,
    /// 剥落时刻（s，自空档登记起）与剥落后的寿命（s）。
    release: f32,
    life: f32,
    vx: f32,
    vy: f32,
    phase: f32,
    radius: f32,
    ink: Ink,
}

impl Dust {
    fn new(rng: &mut Rng, region: &Region, width: f32) -> Self {
        let x = rng.range(region.x.start, region.x.end);
        Self {
            x,
            y: rng.range(region.y.start, region.y.end),
            release: SWEEP * (x / width).clamp(0., 1.) + rng.range(0., RELEASE_JITTER),
            life: rng.range(LIFE_MIN, LIFE_MAX),
            vx: rng.range(-25., 55.),
            vy: rng.range(-60., -12.),
            phase: rng.range(0., TAU),
            radius: rng.range(0.5, 1.1),
            ink: region.ink,
        }
    }

    fn paint(&self, left: f32, top: f32, t: f32, palette: &Palette, window: &mut Window) {
        let age = t - self.release;
        let (x, y, radius, alpha) = if age <= 0. {
            (self.x, self.y, self.radius, GHOST_ALPHA)
        } else if age < self.life {
            let fade = 1. - age / self.life;
            let flare = (age / FLARE).min(1.);
            (
                self.x
                    + self.vx * age
                    + 0.5 * DRIFT * age * age
                    + WOBBLE * age * (self.phase + WOBBLE_FREQ * age).sin(),
                self.y + self.vy * age - 0.5 * RISE * age * age,
                self.radius * (1. - 0.5 * age / self.life),
                (GHOST_ALPHA + (1. - GHOST_ALPHA) * flare) * fade * fade.sqrt(),
            )
        } else {
            return;
        };
        let bounds = Bounds::new(
            point(px(left + x - radius), px(top + y - radius)),
            size(px(2. * radius), px(2. * radius)),
        );
        let color = palette.color(self.ink);
        window.paint_quad(fill(bounds, color.opacity(color.a * alpha)).corner_radii(px(radius)));
    }
}

/// 散布尘埃的矩形区域（相对空档左上角）。
struct Region {
    x: Range<f32>,
    y: Range<f32>,
    density: f32,
    ink: Ink,
}

impl Region {
    fn area(&self) -> f32 {
        (self.x.end - self.x.start).max(0.) * (self.y.end - self.y.start).max(0.)
    }
}

/// 一串「单词」的排版：词长 / 词距范围（px）、笔画半高（占行高）、密度与颜色。
struct Text {
    word: (f32, f32),
    space: (f32, f32),
    half: f32,
    density: f32,
    ink: Ink,
}

const NAME_TEXT: Text = Text {
    word: (24., 72.),
    space: (5., 9.),
    half: 0.09,
    density: 1. / 7.,
    ink: Ink::Text,
};
const META_TEXT: Text = Text {
    word: (18., 48.),
    space: (5., 12.),
    half: 0.06,
    density: 1. / 9.,
    ink: Ink::Muted,
};
/// 其余列：单元格里是短值，词距按列间距。
const CELL_TEXT: Text = Text {
    word: (22., 60.),
    space: (28., 72.),
    half: 0.06,
    density: 1. / 9.,
    ink: Ink::Muted,
};

/// `from..to` 内按 `text` 排出一串单词，中线在 `y`。
fn words(regions: &mut Vec<Region>, rng: &mut Rng, from: f32, to: f32, y: f32, text: &Text) {
    let mut x = from;
    while x < to {
        let end = (x + rng.range(text.word.0, text.word.1)).min(to);
        regions.push(Region {
            x: x..end,
            y: y - text.half..y + text.half,
            density: text.density,
            ink: text.ink,
        });
        x = end + rng.range(text.space.0, text.space.1);
    }
}

/// 按行版式散布尘埃：选择列图标一团主色，文件名列逐行文字（首行正文色，宽松密度的
/// 中行是进度条，其余次要色），其余列是一串串次要色短值。粒子数按面积密度，超出
/// `budget` 时等比稀释。
fn scatter(shape: RowShape, width: f32, budget: usize, seed: u64) -> Vec<Dust> {
    let height = shape.height;
    if height <= 0. || width <= 0. || budget == 0 {
        return Vec::new();
    }
    let mut rng = Rng(seed);
    let mut regions = Vec::with_capacity(32);
    let mid = height * 0.5;
    let icon = shape.icon_size.min(height) * 0.5;
    if icon > 0. {
        regions.push(Region {
            x: shape.icon_center - icon..shape.icon_center + icon,
            y: mid - icon..mid + icon,
            density: ICON_DENSITY,
            ink: Ink::Primary,
        });
    }
    let lines = shape.lines.max(1);
    let name_width = (shape.name_end - shape.name_start).max(0.);
    for line in 0..lines {
        let y = mid + (f32::from(line) - f32::from(lines - 1) * 0.5) * LINE_PITCH * height;
        if line == 0 {
            let end = shape.name_start + name_width * rng.range(0.45, 0.9);
            words(
                &mut regions,
                &mut rng,
                shape.name_start,
                end,
                y,
                &scaled(&NAME_TEXT, height),
            );
        } else if lines == 3 && line == 1 {
            let half = 0.03 * height;
            regions.push(Region {
                x: shape.name_start..shape.name_start + name_width * rng.range(0.3, 1.),
                y: y - half..y + half,
                density: BAR_DENSITY,
                ink: Ink::Primary,
            });
        } else {
            let end = shape.name_start + name_width * rng.range(0.3, 0.7);
            words(
                &mut regions,
                &mut rng,
                shape.name_start,
                end,
                y,
                &scaled(&META_TEXT, height),
            );
        }
    }
    words(
        &mut regions,
        &mut rng,
        shape.name_end + 2. * CELL_PADDING_X,
        width - TABLE_TRAILING_GUTTER - CELL_PADDING_X,
        mid,
        &scaled(&CELL_TEXT, height),
    );
    let expected: f32 = regions
        .iter()
        .map(|region| region.area() * region.density)
        .sum();
    if expected <= 0. {
        return Vec::new();
    }
    let keep = (budget as f32 / expected).min(1.);
    let mut dust = Vec::with_capacity((expected * keep) as usize + regions.len());
    for region in &regions {
        let count = (region.area() * region.density * keep).round() as usize;
        dust.extend((0..count).map(|_| Dust::new(&mut rng, region, width)));
    }
    dust
}

/// 笔画半高从行高比例换算成 px。
fn scaled(text: &Text, height: f32) -> Text {
    Text {
        half: text.half * height,
        ..*text
    }
}

/// 删除留下的空档。
struct Gap {
    /// 空档位于第 `pos` 行（当前可见行下标）之上。
    pos: usize,
    start: Instant,
    seed: u64,
    /// 首次绘制时按当时的行宽散布。
    dust: Vec<Dust>,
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

/// 效果状态：表格代理与尘埃浮层共享。
#[derive(Clone)]
pub(super) struct RowDissolve(Rc<RefCell<State>>);

struct State {
    scroll: UniformListScrollHandle,
    /// 本客户端请求删除、尚未从存储消失的任务 → 请求时刻。
    requested: HashMap<String, Instant>,
    /// `requested` 中当前可见的任务及其可见下标。
    watched: Vec<(String, usize)>,
    /// 进行中的空档，自上而下（`pos` 不减）。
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

    fn prune(&mut self, now: Instant) {
        self.gaps
            .retain(|gap| elapsed(now, gap.start) < EFFECT_SECONDS);
    }
}

impl RowDissolve {
    fn new(scroll: UniformListScrollHandle) -> Self {
        Self(Rc::new(RefCell::new(State {
            scroll,
            requested: HashMap::new(),
            watched: Vec::new(),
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

    /// 重新登记被追踪任务的可见下标：`visit` 把每个可见本地任务的（id, 下标）交给回调。
    fn rewatch(&self, visit: impl FnOnce(&mut dyn FnMut(&str, usize))) {
        let mut state = self.0.borrow_mut();
        let state = &mut *state;
        state.watched.clear();
        if state.requested.is_empty() {
            return;
        }
        visit(&mut |task_id, ix| {
            if state.requested.contains_key(task_id) {
                state.watched.push((task_id.to_owned(), ix));
            }
        });
    }

    /// 可见行重算之后调用：`old_len` / `new_len` 为重算前后的行数，`reshaped` 表示视图
    /// 参数变了（筛选 / 搜索 / 排序 / 分组 / 推迟的重排）。被追踪的任务已从存储消失即
    /// 删除落定，按旧下标登记空档，进行中的空档随之换算到新下标。
    fn settle(
        &self,
        old_len: usize,
        new_len: usize,
        reshaped: bool,
        gone: impl Fn(&str) -> bool,
        now: Instant,
    ) {
        let mut state = self.0.borrow_mut();
        let state = &mut *state;
        let mut removed: Vec<usize> = state
            .watched
            .iter()
            .filter(|(task_id, _)| gone(task_id))
            .map(|(_, ix)| *ix)
            .collect();
        state.requested.retain(|task_id, at| {
            !gone(task_id) && now.saturating_duration_since(*at) < REQUEST_TTL
        });
        state.prune(now);
        if reshaped || state.reduce_motion || new_len + removed.len() != old_len {
            state.gaps.clear();
            return;
        }
        if removed.is_empty() {
            return;
        }
        removed.sort_unstable();
        let view = state.viewport_rows();
        // 旧下标 `pos` 之上被移除的行数即它在新下标里上移的行数。
        let shift = |pos: usize| pos - removed.partition_point(|&row| row < pos);
        let mut old = mem::take(&mut state.gaps).into_iter().peekable();
        let mut gaps = Vec::with_capacity(old.len() + removed.len());
        for (above, &row) in removed.iter().enumerate() {
            // 位于被删行之上（含紧贴其上）的空档排在它前面。
            while let Some(mut gap) = old.next_if(|gap| gap.pos <= row) {
                gap.pos = shift(gap.pos);
                gaps.push(gap);
            }
            if gaps.len() < MAX_GAPS && view.as_ref().is_none_or(|view| view.contains(&row)) {
                state.next_seed = state.next_seed.wrapping_add(1);
                gaps.push(Gap {
                    pos: row - above,
                    start: now,
                    seed: state.next_seed,
                    dust: Vec::new(),
                });
            }
        }
        gaps.extend(old.map(|mut gap| {
            gap.pos = shift(gap.pos);
            gap
        }));
        state.gaps = gaps;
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
        let height = state.shape.height;
        state
            .gaps
            .iter()
            .take_while(|gap| gap.pos <= row)
            .map(|gap| height * (1. - closed(elapsed(now, gap.start))))
            .sum()
    }

    /// 是否有空档尚未收拢完。
    fn sliding(&self, now: Instant) -> bool {
        self.0
            .borrow()
            .gaps
            .iter()
            .any(|gap| elapsed(now, gap.start) < SLIDE_DELAY + SLIDE_DURATION)
    }

    fn active(&self) -> bool {
        !self.0.borrow().gaps.is_empty()
    }

    /// 画尘埃：`body` 为表体（表头之下）的窗口坐标。
    fn paint(&self, body: Bounds<Pixels>, palette: &Palette, now: Instant, window: &mut Window) {
        let mut state = self.0.borrow_mut();
        let state = &mut *state;
        state.prune(now);
        if state.gaps.is_empty() || state.reduce_motion {
            return;
        }
        let shape = state.shape;
        let width = f32::from(body.size.width);
        let budget = MAX_DUST / state.gaps.len();
        let left = f32::from(body.origin.x);
        let (body_top, body_bottom) = (f32::from(body.origin.y), f32::from(body.bottom()));
        let mut top = body_top + f32::from(state.scroll.0.borrow().base_handle.offset().y);
        let gaps = &mut state.gaps;
        window.with_content_mask(Some(ContentMask { bounds: body }), |window| {
            for gap in gaps.iter_mut() {
                let t = elapsed(now, gap.start);
                let gap_top = top + gap.pos as f32 * shape.height;
                top += shape.height * (1. - closed(t));
                if gap_top >= body_bottom || gap_top + shape.height + RISE_REACH <= body_top {
                    continue;
                }
                if gap.dust.is_empty() {
                    gap.dust = scatter(shape, width, budget, gap.seed);
                }
                for dust in &gap.dust {
                    dust.paint(left, gap_top, t, palette, window);
                }
            }
        });
    }

    /// 测试：把所有空档的起点挪到 `start`（远未来 = 定格在刚落定，过去 = 已结束）。
    #[cfg(test)]
    pub(super) fn restart_for_test(&self, start: Instant) {
        for gap in &mut self.0.borrow_mut().gaps {
            gap.start = start;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, time::Duration};

    use gpui::UniformListScrollHandle;

    use super::{RowDissolve, RowShape, SLIDE_DELAY, SLIDE_DURATION, scatter};

    fn fx() -> RowDissolve {
        let fx = RowDissolve::new(UniformListScrollHandle::new());
        fx.set_frame(
            RowShape {
                height: 10.,
                ..RowShape::default()
            },
            false,
        );
        fx
    }

    fn watch(fx: &RowDissolve, rows: &[(&str, usize)]) {
        fx.rewatch(|watch| {
            for &(task_id, ix) in rows {
                watch(task_id, ix);
            }
        });
    }

    fn offsets(fx: &RowDissolve, rows: usize, now: std::time::Instant) -> Vec<f32> {
        (0..rows).map(|row| fx.row_offset(row, now)).collect()
    }

    #[test]
    fn gaps_hold_then_close_and_follow_later_removals() {
        let fx = fx();
        let t0 = std::time::Instant::now();
        let requested = ["x0", "a", "b", "c"].map(String::from);
        fx.note_requested(&requested, t0);
        // 可见：x0 a x2 x3 b x5 x6 c x8；a、b 先落定。
        watch(&fx, &[("x0", 0), ("a", 1), ("b", 4), ("c", 7)]);
        let gone = HashSet::from(["a", "b"]);
        fx.settle(9, 7, false, |id| gone.contains(id), t0);
        // x0 x2 x3 x5 x6 c x8：被删行下方的行先停在原位。
        assert_eq!(offsets(&fx, 7, t0), [0., 10., 10., 20., 20., 20., 20.]);
        assert!(fx.sliding(t0));

        // 稍后 x0 与 c 落定：已有空档换算到新下标，x0 的空档排在 a 的空档之上。
        let t1 = t0 + Duration::from_millis(100);
        watch(&fx, &[("x0", 0), ("c", 5)]);
        let gone = HashSet::from(["x0", "c"]);
        fx.settle(7, 5, false, |id| gone.contains(id), t1);
        // x2 x3 x5 x6 x8
        assert_eq!(offsets(&fx, 5, t1), [20., 20., 30., 30., 40.]);

        // a、b 的空档收拢完时，后落定的仍在收拢中。
        let mid = t0 + Duration::from_secs_f32(SLIDE_DELAY + SLIDE_DURATION);
        let partial = fx.row_offset(4, mid);
        assert!(partial > 0. && partial < 20., "{partial}");
        assert_eq!(fx.row_offset(0, mid), fx.row_offset(1, mid));

        let done = t0 + Duration::from_secs(2);
        assert_eq!(offsets(&fx, 5, done), [0.; 5]);
        assert!(!fx.sliding(done));
    }

    #[test]
    fn unexplained_row_changes_drop_the_gaps() {
        let fx = fx();
        let t0 = std::time::Instant::now();
        fx.note_requested(&["a".to_owned(), "b".to_owned()], t0);
        watch(&fx, &[("a", 1), ("b", 3)]);
        let gone = HashSet::from(["a"]);
        fx.settle(5, 4, false, |id| gone.contains(id), t0);
        assert_eq!(fx.row_offset(3, t0), 10.);

        // 同时插入了一行：行数对不上这次删除，补位直接落位。
        watch(&fx, &[("b", 2)]);
        let gone = HashSet::from(["a", "b"]);
        fx.settle(4, 4, false, |id| gone.contains(id), t0);
        assert_eq!(fx.row_offset(3, t0), 0.);
        assert!(!fx.active());

        // 视图参数变了（筛选 / 排序）：同样不补位。
        fx.note_requested(&["c".to_owned()], t0);
        watch(&fx, &[("c", 0)]);
        let gone = HashSet::from(["c"]);
        fx.settle(4, 3, true, |id| gone.contains(id), t0);
        assert!(!fx.active());
    }

    #[test]
    fn removals_not_requested_here_do_not_animate() {
        let fx = fx();
        let t0 = std::time::Instant::now();
        fx.note_requested(&["a".to_owned()], t0);
        // 别的客户端删掉了可见的 z：没有登记，不留空档。
        watch(&fx, &[("a", 2), ("z", 1)]);
        let gone = HashSet::from(["z"]);
        fx.settle(4, 3, false, |id| gone.contains(id), t0);
        assert!(!fx.active());
    }

    #[test]
    fn dust_is_diluted_to_the_budget() {
        let shape = RowShape {
            height: 56.,
            icon_center: 24.,
            icon_size: 32.,
            name_start: 56.,
            name_end: 480.,
            lines: 3,
        };
        let full = scatter(shape, 1400., usize::MAX, 7);
        assert!(full.len() > 300, "{}", full.len());
        let diluted = scatter(shape, 1400., 120, 7);
        // 逐区域四舍五入：上下各差不到一粒 / 区域。
        assert!(diluted.len() <= 120 + 32, "{}", diluted.len());
        assert!(diluted.len() >= 60, "{}", diluted.len());
    }
}
