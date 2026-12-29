//! 引导视图：开场 → 分步设置 → 收尾，以及各步选择的反馈。

mod pages;
mod start;
mod wizard;

use std::{
    collections::HashMap,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::{
    AccentScheme, BuiltinThemeId, FluxThemeState, ThemeSelection, active_theme, argb_color,
    color_argb,
};
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement as _, PathPromptOptions, Pixels, Point, Render, RenderImage, Rgba, SharedString,
    Styled as _, Subscription, Task, Window, div, point, px,
};
use gpui_component::{
    TitleBar,
    color_picker::{ColorPickerEvent, ColorPickerState},
};

use crate::{
    BrowserTarget, OnboardingEvent, OnboardingHost, PrivacySetting,
    layout::{Layout, TITLE_BAR, view_bounds},
    model::{Action, BrowserChoice, Choices, Folder, Step},
    motion::{DECELERATE, now, progress},
    palette::{BLACK, Palette, PaletteFade, WHITE, fade, mix},
    stage::{
        dot::Anchor,
        drape::{DrapeView, LAMPS, Look, Tone},
        field::FieldView,
        glyph::Glyph,
        sparks::{STREAM_MILLIS, SparksView},
        title::{self, TitleView},
    },
    strings,
    widgets::{Frame, spectrum},
};

/// 默认蓝：背景原图就是这个色相，不必换色。
const DEFAULT_ACCENT: u32 = 0x3B_82F6;
/// 换步时旧内容淡出的毫秒数。
const PAGE_LEAVE: u64 = 130;
/// 新内容全部弹入所需的毫秒数（最后一项的延迟 + 时长）。
const PAGE_ENTER: u64 = 1100;
/// 面板从按钮处展开、收尾时碎开的毫秒数。
const PANEL_UNFOLD: u64 = 850;
const PANEL_DISSOLVE: u64 = 420;
/// 收尾各段的间隔：碎开后停一拍描边，描完露出主界面，背景淡完结束。
const TRACE_AFTER: Duration = Duration::from_millis(840);
const REVEAL_AFTER: Duration = Duration::from_millis(1250);
const REVEAL: Duration = Duration::from_millis(750);
/// 取色器停下这么久才算选定。
const COLOR_SETTLE: Duration = Duration::from_millis(220);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// 开场大字，等用户点「开始」。
    Start,
    /// 大字飞散。
    Launching,
    /// 分步设置。
    Wizard,
    /// 面板碎开，粒子描出主界面轮廓。
    Closing,
    /// 背景淡出，露出主界面。
    Revealing,
}

/// 单步内容里各元素的外框；换步时整组换新，离场的旧内容不会改写新的。
#[derive(Clone, Default)]
struct PageAnchors {
    glyph: Anchor,
    scene: Anchor,
    /// 网页里的下载链接，与接住它的小窗口。
    source: Anchor,
    sink: Anchor,
    cards: [Anchor; 8],
}

/// 正在离场的上一步。
struct Leaving {
    step: Step,
    anchors: PageAnchors,
    direction: f32,
    since: Instant,
}

/// 收尾的一段。
type Finale = fn(&mut OnboardingView, &mut Window, &mut Context<OnboardingView>);

/// 磁力链接标签的去向。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Chips {
    Resting,
    /// 被吸进磁铁。
    Absorbed(Instant),
    /// 从磁铁弹回原位。
    Released(Instant),
    /// 早已被吸走（返回这一步时）。
    Gone,
}

/// 首次安装引导。铺满父元素（相对定位），不透明；结束后由宿主移除，见 [`OnboardingEvent`]。
pub struct OnboardingView {
    translator: Entity<Translator>,
    host: Rc<dyn OnboardingHost>,
    phase: Phase,
    /// 当前阶段开始的时刻。
    since: Instant,
    steps: Vec<Step>,
    index: usize,
    /// 当前步入场的时刻与方向（1 前进、-1 返回、0 首次）。
    page_since: Instant,
    direction: f32,
    leaving: Option<Leaving>,
    page: PageAnchors,

    choices: Choices,
    /// 步骤已按本机情况排定，不再变动。
    settled: bool,
    browsers: Vec<BrowserTarget>,
    /// 系统的「下载」与「桌面」文件夹；取不到的不在其中。
    folders: Vec<Folder>,
    /// 打开引导时磁力 / 种子是否已默认用 FluxDown 打开。
    links_were_default: bool,
    /// 用户亲自选过主题色：之后换主题不再跟着换。
    own_accent: bool,

    palette: PaletteFade,
    /// 下一次配色变化从这一点扩散开。
    reveal_from: Option<Point<Pixels>>,
    /// 面板从这一点展开。
    unfold_from: Point<Pixels>,
    /// 示例下载开始流向 FluxDown 的时刻；`None` = 直接显示结果。
    flow: Option<Instant>,
    chips: Chips,
    /// 保存位置刚换过的时刻。
    path_since: Option<Instant>,
    /// 指针相对示意窗口的偏移（-1..=1）。
    tilt: (f32, f32),
    hovered_orb: Option<usize>,
    /// 各选项上次点中的位置（窗口坐标）。
    picked_at: HashMap<(Step, usize), Point<Pixels>>,

    mark: Anchor,
    panel: Anchor,
    primary: Anchor,
    drape: Entity<DrapeView>,
    field: Entity<FieldView>,
    sparks: Entity<SparksView>,
    title: Entity<TitleView>,
    picker: Entity<ColorPickerState>,
    spectrum: Arc<RenderImage>,
    primary_focus: FocusHandle,

    /// 阶段切换的计时；与单步内的效果分开，换步只取消后者。
    sequence: Option<Task<()>>,
    effect: Option<Task<()>>,
    browse: Option<Task<()>>,
    /// 正在取自定义颜色：背景等颜色停下来再换。
    recolor: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OnboardingEvent> for OnboardingView {}

impl OnboardingView {
    pub fn new(
        translator: Entity<Translator>,
        host: Rc<dyn OnboardingHost>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let palette = Palette::active(cx);
        let accent = active_theme(cx).appearance().accent();
        let own_accent = color_argb(accent) != native_accent(current_theme(cx)).1;
        let lines = headline(&translator, cx);
        let drape = cx.new(|cx| DrapeView::new(start_look(cx), window, cx));
        let field = cx.new(|_| FieldView::new());
        let title = cx.new(|cx| TitleView::new(lines, cx));
        let picker = cx.new(|cx| ColorPickerState::new(window, cx).default_value(accent));
        let subscriptions = vec![
            cx.observe(&translator, |this: &mut Self, translator, cx| {
                let lines = headline(&translator, cx);
                this.title
                    .update(cx, |title, cx| title.set_lines(lines, cx));
                cx.notify();
            }),
            cx.observe_global::<FluxThemeState>(Self::sync_theme),
            cx.subscribe_in(&picker, window, Self::on_custom_color),
        ];
        let primary_focus = cx.focus_handle();
        window.focus(&primary_focus, cx);
        let mut this = Self {
            translator,
            host,
            phase: Phase::Start,
            since: now(cx),
            steps: Vec::new(),
            index: 0,
            page_since: now(cx),
            direction: 0.,
            leaving: None,
            page: PageAnchors::default(),
            choices: Choices::default(),
            settled: false,
            browsers: Vec::new(),
            folders: Vec::new(),
            links_were_default: false,
            own_accent,
            palette: PaletteFade::new(palette),
            reveal_from: None,
            unfold_from: Point::default(),
            flow: None,
            chips: Chips::Resting,
            path_since: None,
            tilt: (0., 0.),
            hovered_orb: None,
            picked_at: HashMap::new(),
            mark: Anchor::default(),
            panel: Anchor::default(),
            primary: Anchor::default(),
            drape,
            field,
            sparks: cx.new(|_| SparksView::new()),
            title,
            picker,
            spectrum: spectrum(),
            primary_focus,
            sequence: None,
            effect: None,
            browse: None,
            recolor: None,
            _subscriptions: subscriptions,
        };
        this.paint_stage(None, cx);
        // 从近乎全黑到光落下来，图标随后聚成。
        this.drape.update(cx, |drape, cx| drape.light(2.4, 0.9, cx));
        this.effect = Some(Self::after(
            Duration::from_millis(250),
            window,
            cx,
            |this, _, cx| {
                let mark = this.mark.clone();
                this.field
                    .update(cx, |field, cx| field.form(Glyph::Logo, &mark, cx));
            },
        ));
        this
    }

    fn text(&self, key: &'static str, cx: &App) -> SharedString {
        SharedString::from(self.translator.read(cx).text(key).to_owned())
    }

    fn step(&self) -> Step {
        self.steps.get(self.index).copied().unwrap_or(Step::Done)
    }

    fn is_last(&self) -> bool {
        self.index + 1 >= self.steps.len()
    }

    /// 延后执行；减弱动态效果时不等待。返回的任务被丢弃即取消。
    fn after(
        delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        let wait = (!cx.reduce_motion()).then_some(delay);
        cx.spawn_in(window, async move |this, cx| {
            if let Some(delay) = wait {
                cx.background_executor().timer(delay).await;
            }
            let Ok(()) = this.update_in(cx, run) else {
                // 引导或窗口已关闭。
                return;
            };
        })
    }

    // ───────────────────────── 舞台 ─────────────────────────

    fn paint_stage(&mut self, from: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let palette = Palette::active(cx);
        let accent = palette.accent;
        let (look, tints) = if matches!(self.phase, Phase::Start | Phase::Launching) {
            (start_look(cx), (mix(accent, WHITE, 0.78), WHITE))
        } else if palette.is_light() {
            (wizard_look(cx), (accent, mix(accent, BLACK, 0.16)))
        } else {
            (wizard_look(cx), (accent, mix(accent, WHITE, 0.34)))
        };
        self.drape
            .update(cx, |drape, cx| drape.show(look, from, cx));
        self.field
            .update(cx, |field, cx| field.tint(tints.0, tints.1, cx));
    }

    /// 主题或主题色变了（含系统明暗切换）：配色过渡，背景从点击处扩散换新。
    fn sync_theme(&mut self, cx: &mut Context<Self>) {
        let reduce_motion = cx.reduce_motion();
        self.palette
            .retarget(Palette::active(cx), now(cx), reduce_motion);
        let from = self.reveal_from.take();
        if self.recolor.is_none() {
            self.paint_stage(from, cx);
        }
        cx.notify();
    }

    /// 从一点荡开：背景的光向前一荡，粒子被推开再归位。
    fn shock(&self, at: Point<Pixels>, power: f32, cx: &mut Context<Self>) {
        self.field
            .update(cx, |field, cx| field.shock(at, power, cx));
        self.drape.update(cx, |drape, cx| drape.pulse(power, cx));
    }

    fn burst(&self, at: Point<Pixels>, count: usize, power: f32, cx: &mut Context<Self>) {
        self.burst_in(at, count, power, Palette::active(cx).accent, cx);
    }

    fn burst_in(
        &self,
        at: Point<Pixels>,
        count: usize,
        power: f32,
        color: Rgba,
        cx: &mut Context<Self>,
    ) {
        self.sparks.update(cx, |sparks, cx| {
            sparks.burst(at, count, power, color, cx);
        });
    }

    fn stream(
        &self,
        from: Point<Pixels>,
        to: Point<Pixels>,
        count: usize,
        spread: f32,
        cx: &mut Context<Self>,
    ) {
        let accent = Palette::active(cx).accent;
        self.sparks.update(cx, |sparks, cx| {
            sparks.stream(from, to, count, spread, accent, cx);
        });
    }

    fn form(&self, glyph: Glyph, cx: &mut Context<Self>) {
        self.field
            .update(cx, |field, cx| field.form(glyph, &self.page.glyph, cx));
    }

    fn scatter(&self, cx: &mut Context<Self>) {
        self.field.update(cx, |field, cx| field.scatter(cx));
    }

    // ───────────────────────── 阶段 ─────────────────────────

    fn enter_phase(&mut self, phase: Phase, cx: &mut Context<Self>) {
        self.phase = phase;
        self.since = now(cx);
        cx.notify();
    }

    /// 「开始」：大字飞散，随后面板从按钮处展开。
    fn launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Start {
            return;
        }
        let at = self
            .primary
            .center()
            .unwrap_or_else(|| view_bounds(window).center());
        self.effect = None;
        self.enter_phase(Phase::Launching, cx);
        self.scatter(cx);
        self.shock(at, 1.7, cx);
        self.burst(at, 120, 1.7, cx);
        self.title.update(cx, |title, cx| title.leave(cx));
        let look = wizard_look(cx);
        self.drape.update(cx, |drape, cx| drape.prepare(look, cx));
        self.sequence = Some(Self::after(
            title::leave_duration(),
            window,
            cx,
            move |this, window, cx| this.open_wizard(at, window, cx),
        ));
    }

    /// 按本机探测结果排出能做的步骤与初始选择。
    fn detect(&mut self, cx: &App) {
        self.browsers = self.host.browsers(cx);
        self.folders = [
            self.host.downloads_dir().map(Folder::Downloads),
            self.host.desktop_dir().map(Folder::Desktop),
        ]
        .into_iter()
        .flatten()
        .collect();
        self.links_were_default = self.host.opens_links(cx);
        self.steps = Step::available(!self.browsers.is_empty(), self.host.links_supported(cx));
        let folder = self.host.save_dir(cx).map(|dir| {
            let known = self.folders.iter().find(|folder| folder.path() == dir);
            known.cloned().unwrap_or(Folder::Other(dir))
        });
        self.choices = Choices::new(&self.browsers, self.links_were_default, folder);
    }

    fn open_wizard(&mut self, from: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.detect(cx);
        self.unfold_from = from;
        self.enter_phase(Phase::Wizard, cx);
        self.paint_stage(Some(from), cx);
        let panel = self.panel.clone();
        self.drape
            .update(cx, |drape, cx| drape.raise_plate(&panel, cx));
        self.show(0, 0., window, cx);
    }

    fn show(&mut self, index: usize, direction: f32, window: &mut Window, cx: &mut Context<Self>) {
        let anchors = std::mem::take(&mut self.page);
        if direction != 0. && !cx.reduce_motion() {
            self.leaving = Some(Leaving {
                step: self.step(),
                anchors,
                direction,
                since: now(cx),
            });
        }
        self.index = index;
        self.direction = direction;
        self.page_since = now(cx);
        self.effect = None;
        self.browse = None;
        self.flow = None;
        self.path_since = None;
        self.hovered_orb = None;
        self.tilt = (0., 0.);
        self.scatter(cx);
        // 每走一步，光往下走一段，走完正好到底。
        let walked = index as f32 / self.steps.len().saturating_sub(1).max(1) as f32;
        self.drape.update(cx, |drape, cx| {
            drape.light(1. + walked * (LAMPS - 2) as f32, 1.6, cx);
        });
        match self.step() {
            Step::Theme | Step::Accent | Step::Browser => {}
            Step::Links => {
                self.chips = match self.choices.links {
                    Some(true) => Chips::Gone,
                    _ => Chips::Resting,
                };
                if self.choices.links != Some(false) {
                    self.form(Glyph::Magnet, cx);
                }
            }
            Step::Folder => self.form(folder_glyph(self.choices.folder.as_ref()), cx),
            Step::Privacy => self.form(Glyph::Shield, cx),
            Step::Done => self.form(Glyph::Logo, cx),
        }
        window.focus(&self.primary_focus, cx);
        cx.notify();
    }

    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Wizard {
            return;
        }
        if let Some(at) = self.primary.center() {
            self.burst(at, 24, 0.8, cx);
        }
        if self.is_last() {
            self.finish(window, cx);
        } else {
            // 探测可能比开场动画慢：外观两步用不到结果，首次离开时再读一遍。
            if self.step() == Step::Accent && !self.settled {
                self.settled = true;
                self.detect(cx);
            }
            self.apply_choice(cx);
            self.show(self.index + 1, 1., window, cx);
        }
    }

    fn retreat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase == Phase::Wizard && self.index > 0 {
            self.show(self.index - 1, -1., window, cx);
        }
    }

    /// 把当前步的选择交给宿主。
    fn apply_choice(&mut self, cx: &mut Context<Self>) {
        match self.choices.take_action(self.step()) {
            Some(Action::InstallExtension(browser)) => self.host.install_extension(browser, cx),
            Some(Action::SetOpensLinks(enabled)) => self.host.set_opens_links(enabled, cx),
            Some(Action::SetSaveDir(dir)) => self.host.set_save_dir(&dir, cx),
            None => {}
        }
    }

    /// 收尾：面板碎开、粒子收成一点 → 描出主界面轮廓 → 主界面从轮廓里露出来。
    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Wizard {
            return;
        }
        self.apply_choice(cx);
        self.effect = None;
        self.browse = None;
        self.enter_phase(Phase::Closing, cx);
        cx.emit(OnboardingEvent::Completed);
        let accent = Palette::active(cx).accent;
        let (panel, view) = (self.panel.get(), view_bounds(window));
        self.sparks.update(cx, |sparks, cx| {
            sparks.dissolve(panel, 700, accent, cx);
        });
        self.shock(
            self.primary.center().unwrap_or_else(|| view.center()),
            1.3,
            cx,
        );
        self.drape.update(cx, |drape, cx| drape.drop_plate(cx));
        self.field.update(cx, |field, cx| {
            field.collapse(view.center(), view.size.height.into(), cx);
        });
        let motion = !cx.reduce_motion();
        self.sequence = Some(cx.spawn_in(window, async move |this, cx| {
            let stages: [(Duration, Finale); 3] = [
                (TRACE_AFTER, Self::trace_shell),
                (REVEAL_AFTER, Self::reveal_shell),
                (REVEAL, Self::complete),
            ];
            for (delay, stage) in stages {
                if motion {
                    cx.background_executor().timer(delay).await;
                }
                let Ok(()) = this.update_in(cx, stage) else {
                    // 引导或窗口已关闭。
                    return;
                };
            }
        }));
    }

    fn trace_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = view_bounds(window);
        let regions = self.host.shell_regions(cx);
        self.drape.update(cx, |drape, cx| drape.push_in(cx));
        self.shock(view.center(), 2., cx);
        self.burst(view.center(), 150, 2., cx);
        self.field.update(cx, |field, cx| {
            field.trace(&regions, view.size.height.into(), cx);
        });
    }

    fn reveal_shell(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.enter_phase(Phase::Revealing, cx);
        cx.emit(OnboardingEvent::Revealing);
    }

    fn complete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drape.update(cx, |drape, cx| drape.release(window, cx));
        cx.emit(OnboardingEvent::Finished);
    }

    // ───────────────────────── 选择 ─────────────────────────

    /// 点中的位置；键盘选中没有坐标，取选项中心。
    fn origin(&self, event: &ClickEvent, index: usize) -> Point<Pixels> {
        match event {
            ClickEvent::Keyboard(_) => self
                .page
                .cards
                .get(index)
                .and_then(Anchor::center)
                .unwrap_or_default(),
            ClickEvent::Mouse(_) | ClickEvent::Touch(_) => event.position(),
        }
    }

    /// 选中第 `index` 项的共同反馈。
    fn celebrate(&mut self, index: usize, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.picked_at.insert((self.step(), index), at);
        self.shock(at, 0.85, cx);
        self.burst(at, 40, 1., cx);
        cx.notify();
    }

    /// 取色器从当前主题色开始挑，不停在打开引导时的颜色上。
    fn sync_picker(&self, argb: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.update(cx, |picker, cx| {
            picker.set_value(argb_color(argb), window, cx);
        });
    }

    fn pick_theme(
        &mut self,
        theme: BuiltinThemeId,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_from = Some(at);
        self.host.select_theme(theme, cx);
        // 没亲自选过主题色时用该主题自带的，色卡上看到的就是换上后的样子。
        let (scheme, argb) = native_accent(Some(theme));
        if !self.own_accent {
            self.host.select_accent(scheme, argb, cx);
            self.sync_picker(argb, window, cx);
        }
        self.shock(at, 0.85, cx);
        self.burst_in(at, 40, 1., rgba(argb), cx);
    }

    fn pick_accent(
        &mut self,
        scheme: AccentScheme,
        argb: u32,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.own_accent = true;
        self.reveal_from = Some(at);
        // 刚拖过取色器又改选预设：不再等那次换色，它会把自定义色的火花放出来。
        self.recolor = None;
        self.host.select_accent(scheme, argb, cx);
        self.sync_picker(argb, window, cx);
        self.shock(at, 0.85, cx);
        self.burst_in(at, 40, 1., rgba(argb), cx);
        cx.notify();
    }

    fn on_custom_color(
        &mut self,
        _: &Entity<ColorPickerState>,
        event: &ColorPickerEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ColorPickerEvent::Change(Some(color)) = event else {
            return;
        };
        let argb = color_argb(*color);
        if self.own_accent && argb == color_argb(active_theme(cx).appearance().accent()) {
            return;
        }
        self.own_accent = true;
        // 拖动滑块时每动一下都会来一次：界面立即跟着变，背景换色要重新解码，等停下来再做。
        self.recolor = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COLOR_SETTLE).await;
            let Ok(()) = this.update(cx, |this, cx| {
                this.recolor = None;
                let orb = this.page.cards.get(AccentScheme::ALL.len() - 1);
                let at = orb.and_then(Anchor::center);
                this.paint_stage(at, cx);
                if let Some(at) = at {
                    this.shock(at, 0.85, cx);
                    this.burst_in(at, 40, 1., rgba(argb), cx);
                }
            }) else {
                // 引导已结束。
                return;
            };
        }));
        self.host.select_accent(AccentScheme::Custom, argb, cx);
    }

    fn pick_browser(
        &mut self,
        choice: BrowserChoice,
        index: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choices.browser = Some(choice);
        self.celebrate(index, at, cx);
        self.effect = None;
        self.flow = None;
        let (Some(from), Some(sink)) = (self.page.source.center(), self.page.sink.center()) else {
            return;
        };
        if choice == BrowserChoice::NotNow || cx.reduce_motion() {
            return;
        }
        self.flow = Some(now(cx));
        // 落在接收窗口第一行的进度条上。
        let to = point(sink.x, self.page.sink.get().top() + px(72.));
        self.stream(from, to, 190, 26., cx);
        self.effect = Some(Self::after(
            Duration::from_millis(STREAM_MILLIS),
            window,
            cx,
            move |this, _, cx| {
                this.burst(to, 40, 1., cx);
                this.shock(to, 0.7, cx);
            },
        ));
    }

    fn pick_links(
        &mut self,
        enable: bool,
        index: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let absorbed = matches!(self.chips, Chips::Absorbed(_) | Chips::Gone);
        self.choices.links = Some(enable);
        self.celebrate(index, at, cx);
        let Some(center) = self.page.glyph.center() else {
            return;
        };
        if !enable {
            self.effect = None;
            self.scatter(cx);
            self.shock(center, 1.1, cx);
            self.chips = if absorbed && !cx.reduce_motion() {
                Chips::Released(now(cx))
            } else {
                Chips::Resting
            };
            return;
        }
        self.form(Glyph::Magnet, cx);
        if cx.reduce_motion() {
            self.chips = Chips::Gone;
            return;
        }
        if absorbed {
            return;
        }
        self.chips = Chips::Absorbed(now(cx));
        self.effect = Some(cx.spawn_in(window, async move |this, cx| {
            for index in 0..pages::CHIPS.len() {
                let wait = if index == 0 {
                    pages::CHIP_DELAY + pages::CHIP_FLIGHT
                } else {
                    pages::CHIP_STAGGER
                };
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                let Ok(()) = this.update(cx, |this, cx| {
                    this.burst(center, 34, 0.9, cx);
                    this.shock(center, 0.55, cx);
                }) else {
                    // 引导已结束。
                    return;
                };
            }
        }));
    }

    fn pick_folder(
        &mut self,
        folder: Folder,
        index: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.form(folder_glyph(Some(&folder)), cx);
        self.choices.folder = Some(folder);
        self.path_since = (!cx.reduce_motion()).then(|| now(cx));
        self.celebrate(index, at, cx);
        if let Some(center) = self.page.glyph.center() {
            self.pour(at, center, 130, 40., 0.75, 36, window, cx);
        }
    }

    /// 打开系统选择器；取消则保持原来的选择。已经开着一个时不再叠一个。
    fn browse_folder(
        &mut self,
        index: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.browse.is_some() {
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        self.browse = Some(cx.spawn_in(window, async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) | Err(_) => None,
                Ok(Err(error)) => {
                    log::warn!("folder picker is unavailable: {error:#}");
                    None
                }
            };
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.browse = None;
                if let Some(path) = path {
                    this.pick_folder(Folder::Other(path), index, at, window, cx);
                }
            }) else {
                // 引导或窗口已关闭。
                return;
            };
        }));
    }

    fn toggle_privacy(
        &mut self,
        setting: PrivacySetting,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let enabled = !self.host.privacy(setting, cx);
        self.host.set_privacy(setting, enabled, cx);
        cx.notify();
        let (Some(from), Some(center)) = (
            self.page.cards.get(index).and_then(Anchor::center),
            self.page.glyph.center(),
        ) else {
            return;
        };
        if enabled {
            self.pour(from, center, 80, 12., 0.6, 0, window, cx);
        } else {
            self.effect = None;
            let muted = Palette::active(cx).muted;
            self.burst_in(from, 22, 0.5, muted, cx);
            self.form(Glyph::Shield, cx);
        }
    }

    /// 火花从 `from` 流进图形，到齐后荡开一下。
    #[expect(clippy::too_many_arguments, reason = "一次性的视觉参数，各处取值不同")]
    fn pour(
        &mut self,
        from: Point<Pixels>,
        center: Point<Pixels>,
        count: usize,
        spread: f32,
        power: f32,
        sparks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stream(from, center, count, spread, cx);
        self.effect = (!cx.reduce_motion()).then(|| {
            Self::after(
                Duration::from_millis(STREAM_MILLIS),
                window,
                cx,
                move |this, _, cx| {
                    this.shock(center, power, cx);
                    this.burst(center, sparks, 0.8, cx);
                },
            )
        });
    }

    // ───────────────────────── 指针 ─────────────────────────

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = view_bounds(window);
        let across = (event.position.x - view.origin.x) / view.size.width;
        self.drape.update(cx, |drape, cx| drape.point(across, cx));
        self.field.update(cx, |field, cx| {
            field.point(event.position, view.size.height.into(), cx);
        });
        match self.phase {
            Phase::Start => self
                .title
                .update(cx, |title, cx| title.point(event.position, cx)),
            Phase::Wizard if !cx.reduce_motion() => {
                let scene = self.page.scene.get();
                if scene.is_empty() {
                    return;
                }
                let offset = event.position - scene.center();
                let tilt = (
                    (offset.x / scene.size.width).clamp(-1., 1.),
                    (offset.y / scene.size.height).clamp(-1., 1.),
                );
                if tilt != self.tilt {
                    self.tilt = tilt;
                    cx.notify();
                }
            }
            Phase::Launching | Phase::Wizard | Phase::Closing | Phase::Revealing => {}
        }
    }

    /// 点在空处：开场任意处、设置阶段的面板之外。
    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let empty = match self.phase {
            Phase::Start => true,
            Phase::Wizard => !self.panel.get().contains(&event.position),
            Phase::Launching | Phase::Closing | Phase::Revealing => false,
        };
        if empty {
            self.shock(event.position, 0.8, cx);
            self.burst(event.position, 26, 0.7, cx);
        }
    }

    // ───────────────────────── 渲染 ─────────────────────────

    fn frame(&self, window: &Window, cx: &App) -> Frame {
        let time = now(cx);
        let layout = Layout::new(view_bounds(window).size);
        Frame {
            time,
            palette: self.palette.at(time),
            layout,
            // 版面是固定的几何构图，文字放大到装不下之前为止。
            scale: f32::from(active_theme(cx).text_extent(1.)).clamp(0.85, 1.3),
        }
    }

    fn is_animating(&self, frame: &Frame) -> bool {
        let elapsed = frame.since(self.since);
        let entering = frame.since(self.page_since) < Duration::from_millis(PAGE_ENTER);
        let running = |since: Option<Instant>, length: u64| {
            since.is_some_and(|since| frame.since(since) < Duration::from_millis(length))
        };
        match self.phase {
            Phase::Start => elapsed < start::ENTER,
            Phase::Launching | Phase::Revealing => true,
            Phase::Closing => elapsed < Duration::from_millis(PANEL_DISSOLVE),
            Phase::Wizard => {
                entering
                    || self.leaving.is_some()
                    || self.palette.is_fading(frame.time)
                    || elapsed < Duration::from_millis(PANEL_UNFOLD)
                    || running(self.flow, STREAM_MILLIS)
                    || running(self.path_since, pages::PATH_DELAY + pages::PATH_REVEAL)
                    || match self.chips {
                        Chips::Absorbed(since) | Chips::Released(since) => {
                            running(Some(since), pages::CHIPS_SETTLE)
                        }
                        Chips::Resting | Chips::Gone => false,
                    }
            }
        }
    }
}

impl Render for OnboardingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = self.frame(window, cx);
        let still = cx.reduce_motion();
        if self
            .leaving
            .as_ref()
            .is_some_and(|leaving| frame.since(leaving.since) >= Duration::from_millis(PAGE_LEAVE))
        {
            self.leaving = None;
        }
        if !still && self.is_animating(&frame) {
            window.request_animation_frame();
        }
        let content = match self.phase {
            Phase::Start | Phase::Launching => {
                Some(self.render_start(&frame, window, cx).into_any_element())
            }
            Phase::Wizard => Some(self.render_wizard(&frame, window, cx).into_any_element()),
            Phase::Closing
                if !still && frame.since(self.since) < Duration::from_millis(PANEL_DISSOLVE) =>
            {
                Some(self.render_wizard(&frame, window, cx).into_any_element())
            }
            Phase::Closing | Phase::Revealing => None,
        };
        let opacity = match self.phase {
            Phase::Revealing => {
                1. - DECELERATE.sample(progress(
                    frame.since(self.since),
                    0,
                    REVEAL.as_millis() as u64,
                ))
            }
            _ => 1.,
        };
        let on_drape = matches!(self.phase, Phase::Start | Phase::Launching);
        let title_bar_text = if on_drape { WHITE } else { frame.palette.text };
        let layer = || div().absolute().inset_0().size_full();
        layer()
            .id("onboarding")
            .occlude()
            .opacity(opacity)
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .child(layer().child(self.drape.clone()))
            .child(layer().child(self.field.clone()))
            .children(content)
            .child(
                div().absolute().top_0().left_0().right_0().child(
                    TitleBar::new()
                        .h(TITLE_BAR)
                        .bg(fade(BLACK, 0.))
                        .border_color(fade(BLACK, 0.))
                        .text_color(title_bar_text),
                ),
            )
            .child(layer().child(self.sparks.clone()))
    }
}

/// 当前生效的内置主题；用户导入的主题返回 `None`。
fn current_theme(cx: &App) -> Option<BuiltinThemeId> {
    let theme = active_theme(cx);
    match theme.appearance().theme(theme.mode()) {
        ThemeSelection::Builtin(id) => Some(*id),
        ThemeSelection::Custom(_) => None,
    }
}

/// 主题自带的强调色：与某个预设同色就用预设，否则作为自定义色。
fn native_accent(theme: Option<BuiltinThemeId>) -> (AccentScheme, u32) {
    let argb = theme.map_or(AccentScheme::Blue.preset_argb(), |theme| {
        color_argb(theme.colors().primary)
    });
    let scheme = AccentScheme::ALL
        .into_iter()
        .find(|scheme| *scheme != AccentScheme::Custom && scheme.preset_argb() == argb)
        .unwrap_or(AccentScheme::Custom);
    (scheme, argb)
}

fn rgba(argb: u32) -> Rgba {
    argb_color(argb).into()
}

/// 主题色对应的背景色相；默认蓝沿用原图。
fn accent_hue(cx: &App) -> Option<u32> {
    let accent = color_argb(active_theme(cx).appearance().accent()) & 0x00FF_FFFF;
    (accent != DEFAULT_ACCENT).then_some(accent)
}

/// 开场总是暗的，不受主题影响。
fn start_look(cx: &App) -> Look {
    Look {
        tone: Tone::Dark,
        hue: accent_hue(cx),
        wash: None,
    }
}

fn wizard_look(cx: &App) -> Look {
    let palette = Palette::active(cx);
    let light = palette.is_light();
    Look {
        tone: if light { Tone::Light } else { Tone::Dark },
        hue: accent_hue(cx),
        wash: Some(fade(palette.background, if light { 0.3 } else { 0.42 })),
    }
}

fn folder_label(folder: &Folder) -> &'static str {
    match folder {
        Folder::Downloads(_) => strings::FOLDER_DOWNLOADS,
        Folder::Desktop(_) => strings::FOLDER_DESKTOP,
        Folder::Other(_) => strings::FOLDER_OTHER,
    }
}

fn folder_glyph(folder: Option<&Folder>) -> Glyph {
    match folder {
        None => Glyph::Folder,
        Some(Folder::Downloads(_)) => Glyph::Downloads,
        Some(Folder::Desktop(_)) => Glyph::Desktop,
        Some(Folder::Other(_)) => Glyph::Drive,
    }
}

fn headline(translator: &Entity<Translator>, cx: &App) -> [SharedString; 2] {
    let translator = translator.read(cx);
    [strings::HEADLINE_TOP, strings::HEADLINE_BOTTOM]
        .map(|key| SharedString::from(translator.text(key).to_owned()))
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        path::{Path, PathBuf},
    };

    use fluxdown_protocol::browser_extension::BrowserKind;
    use fluxdown_ui_i18n::I18nCatalog;
    use gpui::{Bounds, TestApp, TestAppWindow};

    use super::*;

    /// 只记下主题色；其余一律「没有」。
    #[derive(Default)]
    struct Host(RefCell<Vec<(AccentScheme, u32)>>);

    impl OnboardingHost for Host {
        fn select_theme(&self, _: BuiltinThemeId, _: &mut App) {}
        fn select_accent(&self, scheme: AccentScheme, argb: u32, _: &mut App) {
            self.0.borrow_mut().push((scheme, argb));
        }
        fn browsers(&self, _: &App) -> Vec<BrowserTarget> {
            Vec::new()
        }
        fn install_extension(&self, _: BrowserKind, _: &mut App) {}
        fn links_supported(&self, _: &App) -> bool {
            false
        }
        fn opens_links(&self, _: &App) -> bool {
            false
        }
        fn set_opens_links(&self, _: bool, _: &mut App) {}
        fn downloads_dir(&self) -> Option<PathBuf> {
            None
        }
        fn desktop_dir(&self) -> Option<PathBuf> {
            None
        }
        fn save_dir(&self, _: &App) -> Option<PathBuf> {
            None
        }
        fn set_save_dir(&self, _: &Path, _: &mut App) {}
        fn privacy(&self, _: PrivacySetting, _: &App) -> bool {
            true
        }
        fn set_privacy(&self, _: PrivacySetting, _: bool, _: &mut App) {}
        fn shell_regions(&self, _: &App) -> Vec<Bounds<Pixels>> {
            Vec::new()
        }
    }

    fn open(app: &mut TestApp, host: Rc<Host>) -> TestAppWindow<OnboardingView> {
        app.update(|cx| {
            gpui_component::init(cx);
            fluxdown_ui_theme::init(cx);
        });
        app.open_window(|window, cx| {
            let catalog = I18nCatalog::load_embedded().expect("embedded translations");
            let translator = cx.new(|_| catalog.translator("en"));
            OnboardingView::new(translator, host, window, cx)
        })
    }

    #[test]
    fn the_picker_follows_the_theme_without_counting_as_a_choice() {
        let mut app = TestApp::new();
        let host = Rc::new(Host::default());
        let mut window = open(&mut app, host.clone());
        let nord = native_accent(Some(BuiltinThemeId::Nord));
        window.update(|view, window, cx| {
            view.pick_theme(BuiltinThemeId::Nord, Point::default(), window, cx);
        });
        app.run_until_parked();
        window.read(|view, cx| {
            assert!(!view.own_accent && view.recolor.is_none());
            let shown = view.picker.read(cx).value().map(color_argb);
            assert_eq!(shown, Some(nord.1));
        });
        assert_eq!(*host.0.borrow(), [nord]);

        // 亲自选过之后，换主题不再改主题色，取色器也停在选的颜色上。
        let green = AccentScheme::Green.preset_argb();
        window.update(|view, window, cx| {
            view.pick_accent(AccentScheme::Green, green, Point::default(), window, cx);
            view.pick_theme(BuiltinThemeId::WarmLight, Point::default(), window, cx);
        });
        app.run_until_parked();
        window.read(|view, cx| {
            let shown = view.picker.read(cx).value().map(color_argb);
            assert_eq!(shown, Some(green));
        });
        assert_eq!(*host.0.borrow(), [nord, (AccentScheme::Green, green)]);
    }
}
