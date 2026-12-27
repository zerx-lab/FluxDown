//! 各步的右侧内容：上半是示意（小窗口或粒子图形），下半是选项。

use fluxdown_ui_theme::{AccentScheme, BuiltinThemeId, active_theme, argb_color};
use gpui::{
    Anchor, AnyElement, App, ClickEvent, Context, Div, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled,
    Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_base::{Radio, RadioGroup};
use gpui_component::{Icon, color_picker::ColorPicker, h_flex, v_flex};

use super::{Chips, OnboardingView, PageAnchors, wizard::Entered};
use crate::{
    PrivacySetting,
    model::{BrowserChoice, Folder, Step},
    motion::{DECELERATE, SUCK, lerp, progress, spring},
    stage::{dot, sparks::arrived},
    strings,
    widgets::{
        Frame, ORB, OptionCard, OrbFill, Pick, SwitchRow, download_row, mini_button, mini_window,
        orb, theme_tile,
    },
};

/// 引导里提供的主题；其余内置主题与导入主题在设置里。
const THEMES: [[BuiltinThemeId; 3]; 2] = [
    [
        BuiltinThemeId::DefaultLight,
        BuiltinThemeId::DefaultDark,
        BuiltinThemeId::MidnightBlue,
    ],
    [
        BuiltinThemeId::Nord,
        BuiltinThemeId::WarmLight,
        BuiltinThemeId::Graphite,
    ],
];

/// 内容自下弹入（ms）与起始位移（px）。
const ENTER_DELAY: u64 = 110;
const ENTER_STAGGER: u64 = 70;
const ENTER: u64 = 750;
const ENTER_TRAVEL: f32 = 34.;

/// 磁力链接 / 种子标签：文字与静止时的中心（占图形区域的比例）。
pub(super) const CHIPS: [(&str, f32, f32); 3] = [
    ("magnet:?xt=…", 0.15, 0.2),
    ("linux.torrent", 0.85, 0.34),
    ("magnet:?xt=…", 0.21, 0.85),
];
/// 标签依次被吸走：首个的延迟、错开与飞行时长（ms）。
pub(super) const CHIP_DELAY: u64 = 380;
pub(super) const CHIP_STAGGER: u64 = 130;
pub(super) const CHIP_FLIGHT: u64 = 620;
const CHIP_RETURN: u64 = 750;
/// 两个方向的动画都已结束。
pub(super) const CHIPS_SETTLE: u64 = CHIP_DELAY + 2 * CHIP_STAGGER + CHIP_FLIGHT;

/// 新的保存位置自中间向两侧展开（ms）。
pub(super) const PATH_DELAY: u64 = 250;
pub(super) const PATH_REVEAL: u64 = 650;

/// 一页内容的渲染上下文。
struct Page<'a> {
    anchors: &'a PageAnchors,
    entered: Entered,
    /// 当前页可交互；离场的旧内容只画不响应。
    live: bool,
    frame: &'a Frame,
    /// 路径与链接用的等宽字体。
    mono: SharedString,
}

impl Page<'_> {
    /// 第 `order` 项此刻的纵向位移与不透明度。
    fn entrance(&self, order: u64) -> (Pixels, f32) {
        let settled = self.entered.map_or(1., |entered| {
            spring(progress(
                entered,
                ENTER_DELAY + order * ENTER_STAGGER,
                ENTER,
            ))
        });
        (px(ENTER_TRAVEL * (1. - settled)), settled.clamp(0., 1.))
    }

    fn enter<E: Styled>(&self, element: E, order: u64) -> E {
        let (shift, opacity) = self.entrance(order);
        element.relative().top(shift).opacity(opacity)
    }

    /// 图形区域：粒子画在面板之下，这里只占位并报告位置。
    fn glyph(&self) -> Div {
        let (shift, _) = self.entrance(0);
        self.enter(div(), 0)
            .w_full()
            .flex_1()
            .min_h_0()
            .child(self.anchors.glyph.probe(shift))
    }

    /// 示意区域：居中放小窗口。
    fn scene(&self, content: impl IntoElement) -> Div {
        let (shift, _) = self.entrance(0);
        self.enter(h_flex(), 0)
            .w_full()
            .flex_1()
            .min_h_0()
            .justify_center()
            .child(self.anchors.scene.probe(shift))
            .child(content)
    }

    fn card_anchor(&self, index: usize) -> dot::Anchor {
        self.anchors.cards.get(index).cloned().unwrap_or_default()
    }
}

impl OnboardingView {
    #[expect(clippy::too_many_arguments, reason = "离场与入场两页共用同一渲染函数")]
    pub(super) fn render_page(
        &self,
        step: Step,
        anchors: &PageAnchors,
        entered: Entered,
        live: bool,
        frame: &Frame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let page = Page {
            anchors,
            entered,
            live,
            frame,
            mono: active_theme(cx).tokens().typography.mono.clone(),
        };
        let content = match step {
            Step::Theme => self.theme_page(&page, cx),
            Step::Accent => self.accent_page(&page, window, cx),
            Step::Browser => self.browser_page(&page, window, cx),
            Step::Links => self.links_page(&page, window, cx),
            Step::Folder => self.folder_page(&page, window, cx),
            Step::Privacy => self.privacy_page(&page, window, cx),
            Step::Done => vec![page.glyph().into_any_element()],
        };
        let layout = frame.layout;
        v_flex()
            .absolute()
            .inset_0()
            .size_full()
            .items_center()
            .justify_center()
            .pt(layout.stage_padding.top)
            .pb(layout.stage_padding.bottom)
            .px(layout.stage_padding.left)
            .gap(layout.gap)
            .children(content)
    }

    /// 只有当前页响应点击。
    fn on_pick(
        &self,
        page: &Page,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> Option<Pick> {
        page.live.then(|| -> Pick {
            Box::new(cx.listener(move |this, event, window, cx| run(this, event, window, cx)))
        })
    }

    // ───────────────────────── 主题与主题色 ─────────────────────────

    fn sample_window(&self, page: &Page, cx: &App) -> Div {
        let frame = page.frame;
        let row = |name: SharedString, detail: &'static str, progress: f32| {
            download_row(name, detail.into(), progress, frame)
        };
        let body = v_flex()
            .px(px(14.))
            .pt(px(8.))
            .pb(px(12.))
            .child(row("ubuntu-26.04-desktop.iso".into(), "6.1 GB", 0.72))
            .child(row(self.text(strings::SAMPLE_ARCHIVE, cx), "2.4 GB", 0.41))
            .child(row(self.text(strings::SAMPLE_MANUAL, cx), "18 MB", 1.));
        page.scene(div().w_full().max_w(px(480.)).child(mini_window(
            mini_button(self.text(strings::NEW_DOWNLOAD, cx), frame),
            body,
            self.tilt,
            frame,
        )))
    }

    fn theme_page(&self, page: &Page, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let selected = super::current_theme(cx);
        let mut tiles = v_flex().w_full().max_w(px(600.)).gap(px(12.));
        for (row, themes) in THEMES.iter().enumerate() {
            let mut line = h_flex().w_full().gap(px(12.));
            for (column, theme) in themes.iter().copied().enumerate() {
                let index = row * themes.len() + column;
                line = line.child(theme_tile(
                    ("onboarding-theme", index).into(),
                    self.text(theme.label_key(), cx),
                    &theme,
                    selected == Some(theme),
                    &page.card_anchor(index),
                    page.frame,
                    self.on_pick(page, cx, move |this, event, window, cx| {
                        this.pick_theme(theme, this.origin(event, index), window, cx);
                    }),
                ));
            }
            tiles = tiles.child(line);
        }
        vec![
            self.sample_window(page, cx).into_any_element(),
            page.enter(group("onboarding-themes"), 1)
                .child(tiles)
                .into_any_element(),
        ]
    }

    fn accent_page(
        &self,
        page: &Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let palette = page.frame.palette;
        let layout = page.frame.layout;
        let scheme = active_theme(cx).appearance().color_scheme;
        let mut orbs = page
            .enter(group("onboarding-accents"), 1)
            .w_auto()
            .gap(layout.orb_gap)
            .pt(px(24.))
            .pb(px(18.))
            .px(layout.orb_padding)
            .rounded(px(18.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border);
        for (index, option) in AccentScheme::ALL.into_iter().enumerate() {
            let is_custom = option == AccentScheme::Custom;
            // 主题自带的强调色按自定义色保存，但用户并没有选过「自定义」。
            let selected = scheme == option && (!is_custom || self.own_accent);
            let label = self.text(
                if is_custom {
                    strings::ACCENT_CUSTOM
                } else {
                    option.label_key()
                },
                cx,
            );
            let fill = if is_custom {
                OrbFill::Spectrum(self.spectrum.clone())
            } else {
                OrbFill::Color(argb_color(option.preset_argb()))
            };
            let ball = orb(
                ("onboarding-orb", index).into(),
                fill,
                selected,
                page.live && self.hovered_orb == Some(index),
                window,
                cx,
            );
            let anchor = page.card_anchor(index);
            let hover = cx.listener(move |this, hovered: &bool, _, cx| {
                let hovered = hovered.then_some(index);
                if this.hovered_orb != hovered {
                    this.hovered_orb = hovered;
                    cx.notify();
                }
            });
            orbs = if is_custom {
                orbs.child(
                    orb_frame(div().id(("onboarding-accent", index)), selected, page.frame)
                        .on_hover(hover)
                        .child(anchor.probe(px(0.)))
                        .child(ball)
                        .child(label.clone())
                        // 取色器的触发区盖在色球上，自身不画；弹层不继承选中项的粗体。
                        .when(page.live, |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left(orb_inset(page.frame))
                                    .font_weight(FontWeight::NORMAL)
                                    .child(
                                        ColorPicker::new(&self.picker)
                                            .icon(Icon::empty().size(px(ORB)))
                                            .anchor(Anchor::BottomRight)
                                            .accessibility_label(label)
                                            .featured_colors(Vec::new()),
                                    ),
                            )
                        }),
                )
            } else {
                let argb = option.preset_argb();
                let accent = palette.accent;
                orbs.child(
                    orb_frame(
                        Radio::new(("onboarding-accent", index))
                            .checked(selected)
                            .accessibility_label(label.clone())
                            .when_some(
                                self.on_pick(page, cx, move |this, event, window, cx| {
                                    let at = this.origin(event, index);
                                    this.pick_accent(option, argb, at, window, cx);
                                }),
                                |radio, on_pick| {
                                    radio.on_change(move |_, event, window, cx| {
                                        on_pick(event, window, cx);
                                    })
                                },
                            )
                            .focus_visible(move |style| style.text_color(accent).underline()),
                        selected,
                        page.frame,
                    )
                    .on_hover(hover)
                    .child(anchor.probe(px(0.)))
                    .child(ball)
                    .child(label),
                )
            };
        }
        vec![
            self.sample_window(page, cx).into_any_element(),
            orbs.into_any_element(),
        ]
    }

    // ───────────────────────── 浏览器 ─────────────────────────

    fn browser_page(
        &self,
        page: &Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let frame = page.frame;
        let palette = frame.palette;
        let video = self.text(strings::SAMPLE_VIDEO, cx);
        let installing = matches!(self.choices.browser, Some(BrowserChoice::Install(_)));
        let height = px(178.).min(frame.layout.panel.size.height * 0.3);
        let kept = self.choices.browser == Some(BrowserChoice::NotNow);
        let link = self
            .translator
            .read(cx)
            .text_with(strings::WEB_DOWNLOAD, &[("name", video.as_ref())]);
        let web = mini_window(
            self.text(strings::WEB_PAGE, cx),
            v_flex()
                .items_center()
                .pt(px(34.))
                .px(px(8.))
                .child(
                    div()
                        .relative()
                        .max_w_full()
                        .px(px(14.))
                        .py(px(10.))
                        .rounded(px(9.))
                        .bg(palette.raised)
                        .text_size(frame.text(13.))
                        .child(page.anchors.source.probe(px(0.)))
                        .child(div().truncate().child(SharedString::from(link))),
                )
                .when(kept, |body| {
                    body.child(
                        div()
                            .pt(px(22.))
                            .text_color(palette.muted)
                            .text_center()
                            .child(self.text(strings::WEB_KEPT, cx)),
                    )
                }),
            self.tilt,
            frame,
        )
        .min_h(height);
        let received = if installing {
            let flowed = self
                .flow
                .map_or(1., |since| arrived(frame.since(since).as_secs_f32()));
            v_flex().px(px(14.)).pt(px(8.)).child(download_row(
                video,
                format!("{:.0}%", flowed * 100.).into(),
                flowed,
                frame,
            ))
        } else {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(palette.muted)
                .child(self.text(strings::WAITING, cx))
        };
        let client = mini_window(
            mini_button(self.text(strings::NEW_DOWNLOAD, cx), frame),
            received,
            self.tilt,
            frame,
        )
        .min_h(height)
        .child(page.anchors.sink.probe(px(0.)));
        let scene = page.scene(
            h_flex()
                .w_full()
                .max_w(px(620.))
                .gap(px(44.))
                .child(div().flex_1().min_w_0().child(web))
                .child(div().flex_1().min_w_0().child(client)),
        );

        let single = self.browsers.len() == 1;
        let mut cards = Vec::new();
        for (index, browser) in self.browsers.iter().copied().enumerate() {
            let name = browser.kind.label();
            let label = if single {
                self.text(strings::INSTALL_EXTENSION, cx)
            } else {
                self.translator
                    .read(cx)
                    .text_with(strings::INSTALL_TO, &[("browser", name)])
                    .into()
            };
            let note = if browser.installed {
                Some(self.text(strings::EXTENSION_INSTALLED, cx))
            } else {
                single.then(|| name.into())
            };
            let choice = BrowserChoice::Install(browser.kind);
            cards.push(CardSpec {
                label,
                note,
                selected: self.choices.browser == Some(choice),
                on_pick: self.on_pick(page, cx, move |this, event, window, cx| {
                    let at = this.origin(event, index);
                    this.pick_browser(choice, index, at, window, cx);
                }),
            });
        }
        let index = cards.len();
        cards.push(CardSpec {
            label: self.text(strings::NOT_NOW, cx),
            note: None,
            selected: kept,
            on_pick: self.on_pick(page, cx, move |this, event, window, cx| {
                let at = this.origin(event, index);
                this.pick_browser(BrowserChoice::NotNow, index, at, window, cx);
            }),
        });
        vec![
            scene.into_any_element(),
            self.cards(page, Step::Browser, cards, 1, window, cx),
        ]
    }

    // ───────────────────────── 磁力与种子 ─────────────────────────

    fn links_page(
        &self,
        page: &Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let area = page.anchors.glyph.get().size;
        let chips = CHIPS
            .iter()
            .enumerate()
            .filter_map(|(index, (text, x, y))| {
                let away = (
                    (0.5 - x) * f32::from(area.width),
                    (0.5 - y) * f32::from(area.height),
                );
                self.chip(index, text, (*x, *y), away, page)
            });
        let glyph = page.glyph().children(chips);
        let cards = [
            (
                true,
                strings::MAKE_DEFAULT,
                self.links_were_default.then_some(strings::ALREADY_DEFAULT),
            ),
            (false, strings::KEEP_DEFAULT, None),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (enable, label, note))| CardSpec {
            label: self.text(label, cx),
            note: note.map(|note| self.text(note, cx)),
            selected: self.choices.links == Some(enable),
            on_pick: self.on_pick(page, cx, move |this, event, window, cx| {
                let at = this.origin(event, index);
                this.pick_links(enable, index, at, window, cx);
            }),
        })
        .collect();
        vec![
            glyph.into_any_element(),
            self.cards(page, Step::Links, cards, 1, window, cx),
        ]
    }

    /// 一枚链接标签；`away` 是静止位置到磁铁中心的位移。
    fn chip(
        &self,
        index: usize,
        text: &'static str,
        rest: (f32, f32),
        away: (f32, f32),
        page: &Page,
    ) -> Option<impl IntoElement + use<>> {
        let frame = page.frame;
        let (travel, size, opacity) = match self.chips {
            Chips::Resting => (0., 1., 1.),
            Chips::Gone => return None,
            Chips::Absorbed(since) => {
                let delay = CHIP_DELAY + index as u64 * CHIP_STAGGER;
                let along = SUCK.sample(progress(frame.since(since), delay, CHIP_FLIGHT));
                if along >= 1. {
                    return None;
                }
                // 先向外一缩，再被吸进去。
                if along < 0.3 {
                    (-0.12 * along / 0.3, 1., 1.)
                } else {
                    let rush = (along - 0.3) / 0.7;
                    (lerp(-0.12, 1., rush), lerp(1., 0.1, rush), 1. - rush)
                }
            }
            Chips::Released(since) => {
                let settled = spring(progress(frame.since(since), 0, CHIP_RETURN));
                (
                    0.5 * (1. - settled),
                    lerp(0.6, 1., settled),
                    settled.clamp(0., 1.),
                )
            }
        };
        let palette = frame.palette;
        // 零尺寸的居中容器：标签缩放时中心不动。
        Some(
            div()
                .absolute()
                .left(relative(rest.0))
                .top(relative(rest.1))
                .ml(px(away.0 * travel))
                .mt(px(away.1 * travel))
                .size_0()
                .flex()
                .items_center()
                .justify_center()
                .opacity(opacity)
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .px(px(13. * size))
                        .py(px(9. * size))
                        .rounded(px(10. * size))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .font_family(page.mono.clone())
                        .text_size(frame.text(13. * size))
                        .line_height(relative(1.5))
                        .child(text),
                ),
        )
    }

    // ───────────────────────── 保存位置 ─────────────────────────

    fn folder_page(
        &self,
        page: &Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut cards = Vec::new();
        for (index, folder) in self.folders.iter().cloned().enumerate() {
            cards.push(CardSpec {
                label: self.text(super::folder_label(&folder), cx),
                note: None,
                selected: self.choices.folder.as_ref() == Some(&folder),
                on_pick: self.on_pick(page, cx, move |this, event, window, cx| {
                    let at = this.origin(event, index);
                    this.pick_folder(folder.clone(), index, at, window, cx);
                }),
            });
        }
        let index = cards.len();
        cards.push(CardSpec {
            label: self.text(strings::FOLDER_OTHER, cx),
            note: None,
            selected: matches!(self.choices.folder, Some(Folder::Other(_))),
            on_pick: self.on_pick(page, cx, move |this, event, window, cx| {
                let at = this.origin(event, index);
                this.browse_folder(index, at, window, cx);
            }),
        });
        let path = self.folder_path(page);
        vec![
            page.glyph().into_any_element(),
            path.into_any_element(),
            self.cards(page, Step::Folder, cards, 2, window, cx),
        ]
    }

    /// 选中的保存位置；换位置时自中间向两侧展开。
    fn folder_path(&self, page: &Page) -> Div {
        let frame = page.frame;
        let palette = frame.palette;
        let shown = self.path_since.map_or(1., |since| {
            DECELERATE.sample(progress(frame.since(since), PATH_DELAY, PATH_REVEAL))
        });
        let slot = page
            .enter(h_flex(), 1)
            .flex_none()
            .w_full()
            .max_w(px(560.))
            .h(frame.text(40.))
            .justify_center();
        let Some(folder) = &self.choices.folder else {
            return slot;
        };
        let path = SharedString::from(folder.path().display().to_string());
        slot.child(
            h_flex()
                .max_w(relative(shown))
                .min_w_0()
                .overflow_hidden()
                .justify_center()
                .opacity(shown)
                .child(
                    div()
                        .min_w_0()
                        .px(px(16.))
                        .py(px(7.))
                        .rounded(px(10.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .font_family(page.mono.clone())
                        .text_size(frame.text(15.))
                        .line_height(relative(1.6))
                        .whitespace_nowrap()
                        .text_ellipsis_middle()
                        .child(path),
                ),
        )
    }

    // ───────────────────────── 隐私 ─────────────────────────

    fn privacy_page(
        &self,
        page: &Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = page
            .enter(v_flex(), 1)
            .flex_none()
            .w_full()
            .max_w(px(560.))
            .gap(px(12.));
        for (index, (setting, title, text)) in [
            (
                PrivacySetting::Analytics,
                strings::ANALYTICS,
                strings::ANALYTICS_TEXT,
            ),
            (PrivacySetting::CdnNetwork, strings::CDN, strings::CDN_TEXT),
        ]
        .into_iter()
        .enumerate()
        {
            let on_change = self.on_pick(page, cx, move |this, _, window, cx| {
                this.toggle_privacy(setting, index, window, cx);
            });
            rows = rows.child(
                SwitchRow {
                    id: ("onboarding-privacy", index).into(),
                    title: self.text(title, cx),
                    description: self.text(text, cx),
                    checked: self.host.privacy(setting, cx),
                    anchor: page.card_anchor(index),
                    on_change,
                }
                .render(page.frame, window, cx),
            );
        }
        vec![page.glyph().into_any_element(), rows.into_any_element()]
    }

    // ───────────────────────── 单选卡片组 ─────────────────────────

    fn cards(
        &self,
        page: &Page,
        step: Step,
        cards: Vec<CardSpec>,
        order: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut list = v_flex().w_full().max_w(px(560.)).gap(px(12.));
        for (index, card) in cards.into_iter().enumerate() {
            list = list.child(
                OptionCard {
                    id: ("onboarding-option", step as usize * 10 + index).into(),
                    label: card.label,
                    note: card.note,
                    selected: card.selected,
                    anchor: page.card_anchor(index),
                    origin: self.picked_at.get(&(step, index)).copied(),
                    on_pick: card.on_pick,
                }
                .render(page.frame, window, cx),
            );
        }
        page.enter(group(("onboarding-options", step as usize)), order)
            .child(list)
            .into_any_element()
    }
}

/// 一张单选卡片的内容。
struct CardSpec {
    label: SharedString,
    note: Option<SharedString>,
    selected: bool,
    on_pick: Option<Pick>,
}

/// 单选组：一个 Tab 停靠点，方向键在组内移动。
fn group(id: impl Into<gpui::ElementId>) -> RadioGroup {
    RadioGroup::new(id)
        .flex()
        .flex_none()
        .w_full()
        .justify_center()
}

/// 色球在一格里居中时的左边距。
fn orb_inset(frame: &Frame) -> Pixels {
    (frame.layout.orb_width - px(ORB)) / 2.
}

/// 色球与名称的外框。
fn orb_frame<E: Styled>(element: E, selected: bool, frame: &Frame) -> E {
    let weight = if selected {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::NORMAL
    };
    element
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .w(frame.layout.orb_width)
        .cursor_pointer()
        .text_size(frame.text(13.))
        .line_height(relative(1.5))
        .whitespace_nowrap()
        .font_weight(weight)
}
