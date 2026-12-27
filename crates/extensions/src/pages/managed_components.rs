//! 受管组件子页：每个组件（ffmpeg / yt-dlp）一张卡片 —— 生效状态、系统 PATH、
//! 手动路径、托管安装（版本列表 / 安装 / 更新 / 卸载 / 下载进度）。

use fluxdown_protocol::{
    ApplicationErrorCode, ComponentKind, ComponentStatusDto, ComponentVersions,
    DaemonConfigSnapshot, RpcErrorData,
};
use std::rc::Rc;

use fluxdown_ui_components::{
    BusyHold, ButtonVariant, ControlExt as _, FluxIcon, SlideFrom, StateLayer, card,
    dropdown_trigger, input_with_action, loading_button, loading_icon_button, slide_in,
    tabular_numbers, tooltip_view,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    Anchor, AppContext as _, Context, Div, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{
    Disableable as _, Icon, Sizable as _,
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    progress::Progress,
    spinner::Spinner,
    v_flex,
};

use super::Frame;
use crate::{
    ExtensionsView,
    components::confirm_button::ConfirmButton,
    controller::{
        COMPONENT_KINDS, COMPONENT_MIRROR_KEY, ComponentSummary, component_slot, component_summary,
    },
    error_text, ui,
};

/// 组件标题文案键（插件依赖提醒也用它显示组件名）。
pub fn title_key(kind: ComponentKind) -> &'static str {
    match kind {
        ComponentKind::Ffmpeg => "componentsFfmpegTitle",
        ComponentKind::Ytdlp => "componentsYtdlpTitle",
    }
}

fn desc_key(kind: ComponentKind) -> &'static str {
    match kind {
        ComponentKind::Ffmpeg => "componentsFfmpegDesc",
        ComponentKind::Ytdlp => "componentsYtdlpDesc",
    }
}

fn release_url(kind: ComponentKind) -> &'static str {
    match kind {
        ComponentKind::Ffmpeg => "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases",
        ComponentKind::Ytdlp => "https://github.com/yt-dlp/yt-dlp/releases",
    }
}

fn path_hint_key(kind: ComponentKind, platform: &str) -> &'static str {
    match (kind, platform) {
        (ComponentKind::Ffmpeg, "windows") => "componentsManualPathHintFfmpeg",
        (ComponentKind::Ytdlp, "windows") => "componentsManualPathHintYtdlp",
        (ComponentKind::Ffmpeg, "macos") => "componentsManualPathHintFfmpegMacos",
        (ComponentKind::Ytdlp, "macos") => "componentsManualPathHintYtdlpMacos",
        (ComponentKind::Ffmpeg, _) => "componentsManualPathHintFfmpegLinux",
        (ComponentKind::Ytdlp, _) => "componentsManualPathHintYtdlpLinux",
    }
}

fn install_desc_key(kind: ComponentKind) -> &'static str {
    match kind {
        ComponentKind::Ffmpeg => "componentsInstallSectionDescFfmpeg",
        ComponentKind::Ytdlp => "componentsInstallSectionDescYtdlp",
    }
}

/// 1024 进制的人类可读字节数（`0 B` / `1.5 KB` / `12.3 MB` / `1.0 GB`）。
pub fn format_bytes(bytes: i64) -> String {
    fluxdown_ui_components::size_units::format_bytes(bytes.max(0) as u64, 3)
}

/// 单个组件卡片的本地 UI 状态（快照之外：版本列表、进度、在途操作、路径输入框）。
#[derive(Default)]
pub(crate) struct ComponentUi {
    pub versions: Vec<String>,
    pub latest_stable: String,
    pub versions_loading: bool,
    pub versions_error: Option<String>,
    pub versions_requested: bool,
    pub selected_version: Option<String>,
    /// 展示进度区（本视图发起的安装，或引擎推送的外部安装进度）。
    pub installing: bool,
    /// 本视图发起的安装 RPC 在途。
    pub install_pending: bool,
    pub uninstalling: bool,
    pub saving_path: bool,
    /// 在途的路径写入由「清除」按钮发起（Save 按钮不转圈）。
    pub clearing_path: bool,
    /// 点击「获取版本 / 重试」后的最短转圈保持（渲染时自动拉取不启动）。
    pub versions_hold: BusyHold,
    pub downloaded_bytes: i64,
    pub total_bytes: i64,
    /// 引擎推送的最近一次安装结果（携带服务端 message，RPC 错误不透传）。
    pub last_result: Option<(bool, String)>,
    pub path_input: Option<Entity<InputState>>,
    /// 最近一次同步进输入框的配置值；配置变更且输入框未聚焦时才覆盖用户输入。
    pub path_synced: String,
    /// 用户点选的来源列；未点选时跟随正在使用的来源。
    view: Option<SourceView>,
}

/// 组件的三种来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceView {
    Manual,
    Managed,
    System,
}

impl SourceView {
    const ALL: [Self; 3] = [Self::Manual, Self::Managed, Self::System];

    /// `ComponentStatusDto.source`；`none` 等返回 `None`。
    fn from_wire(source: &str) -> Option<Self> {
        match source {
            "manual" => Some(Self::Manual),
            "managed" => Some(Self::Managed),
            "system" => Some(Self::System),
            _ => None,
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::Manual => "componentsSourceManual",
            Self::Managed => "componentsSourceManaged",
            Self::System => "componentsSourceSystem",
        }
    }
}

/// 组件图标块边长与来源列最小宽度（随字号缩放的基准值）。
const TILE_SIZE: f32 = 34.;
const SOURCE_MIN_WIDTH: f32 = 140.;

#[derive(Default)]
pub(crate) struct ComponentMirrorUi {
    input: Option<Entity<InputState>>,
    synced: String,
    saving: bool,
}

impl ExtensionsView {
    pub(crate) fn render_components(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.prepare_component_mirror(window, cx);
        for kind in COMPONENT_KINDS {
            self.prepare_component(kind, window, cx);
        }
        let theme = active_theme(cx);
        let frame = Frame {
            translator: self.translator.read(cx),
            tokens: theme.tokens(),
            extended: theme.extended(),
            components: theme.components(),
            stale: self.controller.is_stale(),
        };
        let cards = COMPONENT_KINDS
            .into_iter()
            .map(|kind| {
                self.render_component_card(kind, frame, cx)
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        v_flex()
            .w_full()
            .gap(frame.tokens.spacing.md)
            .children(cards)
            .child(self.render_component_mirror(frame, cx))
    }

    fn prepare_component_mirror(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.controller.component_mirror();
        let ui = &mut self.component_mirror;
        if let Some(input) = &ui.input {
            if ui.synced != value && !input.read(cx).focus_handle(cx).is_focused(window) {
                ui.synced = value.to_owned();
                input.update(cx, |input, cx| {
                    input.set_value(value.to_owned(), window, cx)
                });
            }
            return;
        }
        let placeholder = self
            .translator
            .read(cx)
            .text("mobileComponentMirrorBasePlaceholder")
            .to_owned();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(value.to_owned())
                .placeholder(placeholder)
        });
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_component_mirror(window, cx);
            }
        })
        .detach();
        ui.synced = value.to_owned();
        ui.input = Some(input);
    }

    fn render_component_mirror(&self, frame: Frame<'_>, cx: &Context<Self>) -> impl IntoElement {
        let translator = frame.translator;
        let ui = &self.component_mirror;
        let busy = frame.stale || ui.saving;
        card(cx)
            .flex()
            .flex_col()
            .w_full()
            .gap(frame.tokens.spacing.sm)
            .p(frame.tokens.spacing.lg)
            .child(ui::title_text(
                translator.text("mobileComponentMirrorBase").to_owned(),
                frame,
            ))
            .child(ui::meta_text(
                translator.text("mobileComponentMirrorBaseDesc").to_owned(),
                frame,
            ))
            .child(input_with_action(
                div().w_full().children(
                    ui.input
                        .as_ref()
                        .map(|input| Input::new(input).control(cx).w_full().disabled(busy)),
                ),
                loading_button(
                    "component-mirror-save",
                    translator.text("componentsManualPathSave").to_owned(),
                    ButtonVariant::Secondary,
                    ui.saving,
                    cx,
                )
                .disabled(busy)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.save_component_mirror(window, cx);
                })),
                cx,
            ))
    }

    fn save_component_mirror(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &mut self.component_mirror;
        if self.controller.is_stale() || ui.saving {
            return;
        }
        let Some(input) = &ui.input else {
            return;
        };
        let value = input.read(cx).value();
        if value.trim() == self.controller.component_mirror() {
            return;
        }
        let future = self
            .controller
            .set_component_config(COMPONENT_MIRROR_KEY, value.trim());
        ui.saving = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await.and_then(|value| {
                serde_json::from_value::<DaemonConfigSnapshot>(value).map_err(|_| protocol_error())
            });
            let Ok(()) = this.update_in(cx, |this, window, cx| {
                let ui = &mut this.component_mirror;
                ui.saving = false;
                match result {
                    Ok(config) => {
                        this.controller.apply_config(&config);
                        ui.synced = this.controller.component_mirror().to_owned();
                        if let Some(input) = &ui.input {
                            input.update(cx, |input, cx| {
                                input.set_value(ui.synced.clone(), window, cx);
                            });
                        }
                    }
                    Err(error) => {
                        let message = error_text(this.translator.read(cx), &error);
                        this.toast_error(message, window, cx);
                    }
                }
                cx.notify();
            }) else {
                return;
            };
        })
        .detach();
    }

    /// 渲染前的可变准备：创建路径输入框、同步配置值、懒拉版本列表。
    fn prepare_component(
        &mut self,
        kind: ComponentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = component_slot(kind);
        let manual_path = self.controller.manual_path(kind).to_owned();
        if self.components[slot].path_input.is_none() {
            let placeholder = self
                .translator
                .read(cx)
                .text(path_hint_key(kind, std::env::consts::OS))
                .to_owned();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(manual_path.clone())
                    .placeholder(placeholder)
            });
            cx.subscribe_in(
                &input,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.save_manual_path_from_input(kind, window, cx);
                    }
                },
            )
            .detach();
            let ui = &mut self.components[slot];
            ui.path_input = Some(input);
            ui.path_synced = manual_path.clone();
        }
        let ui = &mut self.components[slot];
        if ui.path_synced != manual_path
            && let Some(input) = &ui.path_input
            && !input.read(cx).focus_handle(cx).is_focused(window)
        {
            ui.path_synced = manual_path.clone();
            input.update(cx, |input, cx| input.set_value(manual_path, window, cx));
        }
        let supported = self
            .controller
            .component(kind)
            .is_some_and(|status| component_summary(status).managed_supported);
        if supported && !self.components[slot].versions_requested && !self.controller.is_stale() {
            self.fetch_versions(kind, window, cx);
        }
    }

    /// 一个组件：状态行、三种来源并排（标出正在使用的）、所选来源的操作与安装进度。
    fn render_component_card(
        &self,
        kind: ComponentKind,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let Frame {
            translator,
            tokens,
            extended,
            stale,
            ..
        } = frame;
        let slot = component_slot(kind);
        let ui = &self.components[slot];
        let status = self.controller.component(kind).map(component_summary);
        let title = translator.text(title_key(kind)).to_owned();
        let available = status.is_some_and(|status| status.source != "none");
        let in_use = status.and_then(|status| SourceView::from_wire(status.source));
        let view = ui.view.or(in_use).unwrap_or(SourceView::Managed);
        let glyph = match kind {
            ComponentKind::Ffmpeg => FluxIcon::Film,
            ComponentKind::Ytdlp => FluxIcon::SquareTerminal,
        };
        let size = active_theme(cx).text_extent(TILE_SIZE);
        let state = match status {
            Some(_) if available => Some((extended.colors.success, "componentsAvailable")),
            Some(_) => Some((extended.colors.warning, "componentsSystemPathNotFound")),
            None => None,
        };
        let header =
            h_flex()
                .w_full()
                .items_center()
                .gap(tokens.spacing.md)
                .child(ui::tile(glyph, size, !available, frame))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(tokens.spacing.xxs)
                        .child(ui::title_text(title.clone(), frame))
                        .child(ui::meta_text(
                            translator.text(desc_key(kind)).to_owned(),
                            frame,
                        )),
                )
                .children(state.map(|(color, key)| {
                    ui::status_dot(color, translator.text(key).to_owned(), frame)
                }));
        let summary = match status {
            // 快照已到但没有该组件：daemon 未编译组件支持（或当前平台不可用）。
            None if !stale => ui::status_line(
                FluxIcon::CircleAlert,
                extended.colors.warning,
                translator.text("settingsUnsupportedOnPlatform").to_owned(),
                frame,
            )
            .into_any_element(),
            None => h_flex()
                .gap(tokens.spacing.sm)
                .items_center()
                .child(
                    Spinner::new()
                        .with_size(extended.icon.md)
                        .color(tokens.colors.muted_foreground),
                )
                .child(ui::meta_text(
                    translator.text("componentsStatusLoading").to_owned(),
                    frame,
                ))
                .into_any_element(),
            Some(status) if !available => {
                let key = if status.managed_supported {
                    "componentsStatusNotFound"
                } else {
                    "componentsStatusNotFoundUnsupported"
                };
                ui::status_line(
                    FluxIcon::CircleAlert,
                    extended.colors.warning,
                    translator.text_with(key, &[("name", &title)]),
                    frame,
                )
                .into_any_element()
            }
            Some(status) => {
                let location = if status.version.is_empty() {
                    status.path.to_owned()
                } else {
                    format!("v{} · {}", status.version, status.path)
                };
                ui::truncated_meta(("component-location", slot), location, frame).into_any_element()
            }
        };
        card(cx)
            .flex()
            .flex_col()
            .w_full()
            .gap(tokens.spacing.md)
            .p(tokens.spacing.lg)
            .child(header)
            .child(summary)
            .children(status.map(|status| self.render_sources(kind, status, view, frame, cx)))
            .child(slide_in(
                SharedString::from(format!("component-view:{slot}:{}", view.label_key())),
                SlideFrom::Below,
                v_flex().w_full().child(match view {
                    SourceView::Manual => self
                        .render_manual_path(kind, &title, frame, cx)
                        .into_any_element(),
                    SourceView::Managed => self
                        .render_install_section(kind, status, &title, frame, cx)
                        .into_any_element(),
                    SourceView::System => self
                        .render_system_path(status, &title, frame)
                        .into_any_element(),
                }),
                cx,
            ))
            .when(ui.installing, |this| {
                this.child(self.render_progress(kind, frame))
            })
    }

    /// 手动指定 / 组件安装 / 系统 PATH 三列；点击切换下方操作区。
    fn render_sources(
        &self,
        kind: ComponentKind,
        status: ComponentSummary<'_>,
        selected: SourceView,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> Div {
        let Frame {
            translator,
            tokens,
            extended,
            ..
        } = frame;
        let slot = component_slot(kind);
        let manual = self.controller.manual_path(kind);
        let min_width = active_theme(cx).text_extent(SOURCE_MIN_WIDTH);
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(tokens.spacing.sm)
            .children(SourceView::ALL.map(|source| {
                let value = match source {
                    SourceView::Manual if manual.is_empty() => {
                        translator.text("componentsManualNotSet").to_owned()
                    }
                    SourceView::Manual => manual.to_owned(),
                    SourceView::Managed if status.has_managed() => {
                        format!("v{}", status.managed_version)
                    }
                    SourceView::Managed => {
                        translator.text("componentsManagedNotInstalled").to_owned()
                    }
                    SourceView::System if status.system_path.is_empty() => {
                        translator.text("componentsSystemPathNotFound").to_owned()
                    }
                    SourceView::System => status.system_path.to_owned(),
                };
                let is_selected = source == selected;
                div()
                    .id((
                        "component-source",
                        slot * SourceView::ALL.len() + source as usize,
                    ))
                    .relative()
                    .flex_1()
                    .min_w(min_width)
                    .flex()
                    .flex_col()
                    .gap(tokens.spacing.xxs)
                    .p(tokens.spacing.sm)
                    .rounded(tokens.radius.md)
                    .border(extended.stroke.thin)
                    .border_color(if is_selected {
                        tokens.colors.primary
                    } else {
                        extended.colors.hairline
                    })
                    .cursor_pointer()
                    .child(
                        StateLayer::new(tokens.radius.md)
                            .hover(extended.colors.row_hover)
                            .selected(extended.colors.nav_selected, is_selected),
                    )
                    .child(
                        h_flex()
                            .gap(tokens.spacing.xs)
                            .items_center()
                            .flex_wrap()
                            .child(ui::title_text(
                                translator.text(source.label_key()).to_owned(),
                                frame,
                            ))
                            .when(
                                SourceView::from_wire(status.source) == Some(source),
                                |this| {
                                    this.child(ui::tone_pill(
                                        translator.text("componentsSourceInUse").to_owned(),
                                        extended.colors.success,
                                        frame,
                                    ))
                                },
                            ),
                    )
                    .child(ui::truncated_meta("value", value, frame))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.components[slot].view = Some(source);
                        cx.notify();
                    }))
            }))
    }

    fn render_system_path(
        &self,
        status: Option<ComponentSummary<'_>>,
        title: &str,
        frame: Frame<'_>,
    ) -> Div {
        let translator = frame.translator;
        let found = status
            .map(|status| status.system_path)
            .filter(|path| !path.is_empty());
        let text = match found {
            Some(path) => path.to_owned(),
            None => translator.text_with("componentsSystemPathMissingHint", &[("name", title)]),
        };
        ui::meta_text(text, frame).w_full()
    }

    fn render_manual_path(
        &self,
        kind: ComponentKind,
        title: &str,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> Div {
        let Frame {
            translator,
            tokens,
            stale,
            ..
        } = frame;
        let slot = component_slot(kind);
        let ui = &self.components[slot];
        let busy = stale || ui.saving_path;
        let has_path = !self.controller.manual_path(kind).is_empty();
        v_flex()
            .w_full()
            .gap(tokens.spacing.sm)
            .child(ui::meta_text(
                translator.text_with("componentsManualPathDesc", &[("name", title)]),
                frame,
            ))
            .child(input_with_action(
                div().w_full().children(
                    ui.path_input
                        .as_ref()
                        .map(|input| Input::new(input).control(cx).w_full().disabled(busy)),
                ),
                h_flex()
                    .gap(tokens.spacing.sm)
                    .items_center()
                    .child(
                        loading_button(
                            ("component-path-save", slot),
                            translator.text("componentsManualPathSave").to_owned(),
                            ButtonVariant::Secondary,
                            ui.saving_path && !ui.clearing_path,
                            cx,
                        )
                        .disabled(busy)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.save_manual_path_from_input(kind, window, cx);
                            },
                        )),
                    )
                    .when(has_path || ui.clearing_path, |this| {
                        let label = SharedString::from(
                            translator.text("componentsManualPathClear").to_owned(),
                        );
                        let hint = label.clone();
                        this.child(
                            loading_icon_button(
                                ("component-path-clear", slot),
                                label,
                                Icon::new(FluxIcon::X)
                                    .with_size(gpui_component::Size::Size(frame.extended.icon.md))
                                    .text_color(tokens.colors.muted_foreground),
                                ButtonVariant::Ghost,
                                ui.clearing_path,
                                cx,
                            )
                            .tooltip(move |window, cx| tooltip_view(hint.clone(), window, cx))
                            .disabled(busy)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.clear_manual_path(kind, window, cx);
                                },
                            )),
                        )
                    }),
                cx,
            ))
    }

    fn render_install_section(
        &self,
        kind: ComponentKind,
        status: Option<ComponentSummary<'_>>,
        title: &str,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> Div {
        let Frame {
            translator,
            tokens,
            stale,
            ..
        } = frame;
        let slot = component_slot(kind);
        let ui = &self.components[slot];
        let releases = ui::action_icon(
            ("component-release", slot),
            FluxIcon::ExternalLink,
            translator.text("componentsOfficialReleases").to_owned(),
            frame,
            cx,
        )
        .on_click(move |_, _, cx| cx.open_url(release_url(kind)));
        let supported = status.is_none_or(|status| status.managed_supported);
        if !supported {
            return h_flex()
                .w_full()
                .items_center()
                .gap(tokens.spacing.sm)
                .child(
                    ui::status_line(
                        FluxIcon::Info,
                        tokens.colors.muted_foreground,
                        translator.text_with("componentsManagedUnsupported", &[("name", title)]),
                        frame,
                    )
                    .flex_1()
                    .min_w_0(),
                )
                .child(releases);
        }
        let has_managed = status.is_some_and(|status| status.has_managed());
        let managed_version = status.map(|status| status.managed_version.to_owned());
        let busy = stale || ui.installing || ui.install_pending || ui.uninstalling;
        let versions_busy = ui.versions_loading || ui.versions_hold.is_held();
        let version_label = ui.selected_version.clone().unwrap_or_else(|| {
            translator
                .text(if ui.versions_loading {
                    "componentsVersionsLoading"
                } else {
                    "componentsVersionSelectPlaceholder"
                })
                .to_owned()
        });
        let versions = ui.versions.clone();
        let selected = ui.selected_version.clone();
        let view = cx.entity().downgrade();
        let menu_max_h = active_theme(cx).density().control * 8.;
        let refresh_label =
            SharedString::from(translator.text("componentsFetchVersionsButton").to_owned());
        let refresh_hint = refresh_label.clone();
        let refresh = loading_icon_button(
            ("component-versions-refresh", slot),
            refresh_label,
            Icon::new(FluxIcon::RotateCw)
                .with_size(gpui_component::Size::Size(frame.extended.icon.md))
                .text_color(tokens.colors.muted_foreground),
            ButtonVariant::Ghost,
            versions_busy,
            cx,
        )
        .tooltip(move |window, cx| tooltip_view(refresh_hint.clone(), window, cx))
        .disabled(versions_busy || stale)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.components[slot].versions_hold.start(cx);
            this.fetch_versions(kind, window, cx);
        }));
        let uninstall = has_managed.then(|| {
            let view = cx.entity().downgrade();
            ConfirmButton::new(
                ("component-uninstall", slot),
                translator.text("componentsUninstallButton").to_owned(),
                translator.text("componentsUninstallArmed").to_owned(),
                Rc::new(move |window, cx| {
                    let Ok(()) = view.update(cx, |this, cx| {
                        this.uninstall_component(kind, window, cx);
                    }) else {
                        // 页面已释放，卸载未提交。
                        return;
                    };
                }),
            )
            .busy(ui.uninstalling)
            .disabled(busy)
        });
        v_flex()
            .w_full()
            .gap(tokens.spacing.sm)
            .child(ui::meta_text(
                translator.text(install_desc_key(kind)).to_owned(),
                frame,
            ))
            .when_some(managed_version.filter(|_| has_managed), |this, version| {
                this.child(ui::meta_text(
                    translator.text_with("componentsManagedVersionLabel", &[("version", &version)]),
                    frame,
                ))
            })
            .when_some(ui.versions_error.clone(), |this, error| {
                this.child(
                    h_flex()
                        .gap(tokens.spacing.sm)
                        .items_center()
                        .child(
                            ui::status_line(
                                FluxIcon::CircleAlert,
                                tokens.colors.destructive,
                                translator.text_with(
                                    "componentsVersionsLoadFailed",
                                    &[("message", &error)],
                                ),
                                frame,
                            )
                            .flex_1()
                            .min_w_0(),
                        )
                        .child(
                            loading_button(
                                ("component-versions-retry", slot),
                                translator.text("componentsRetryVersions").to_owned(),
                                ButtonVariant::Secondary,
                                versions_busy,
                                cx,
                            )
                            .disabled(versions_busy || stale)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.components[slot].versions_hold.start(cx);
                                    this.fetch_versions(kind, window, cx);
                                },
                            )),
                        ),
                )
            })
            // 版本下拉吃满剩余宽度，刷新 / 安装 / 卸载与之同行、同为统一控件档。
            .child(input_with_action(
                dropdown_trigger(
                    Button::new(("component-version-select", slot))
                        .outline()
                        .control(cx),
                    version_label,
                    cx,
                )
                .w_full()
                .disabled(versions.is_empty() || busy)
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                    let menu = versions.iter().fold(menu, |menu, version| {
                        let checked = selected.as_deref() == Some(version.as_str());
                        let view = view.clone();
                        let version = version.clone();
                        menu.item(
                            PopupMenuItem::new(version.clone())
                                .checked(checked)
                                .on_click(move |_, _, cx| {
                                    let Ok(()) = view.update(cx, |this, cx| {
                                        this.components[slot].selected_version =
                                            Some(version.clone());
                                        cx.notify();
                                    }) else {
                                        // 扩展视图已释放，结束回调，不再更新状态。
                                        return;
                                    };
                                }),
                        )
                    });
                    menu.scrollable(true).max_h(menu_max_h)
                }),
                h_flex()
                    .gap(tokens.spacing.sm)
                    .items_center()
                    .child(refresh)
                    .child(
                        loading_button(
                            ("component-install", slot),
                            translator
                                .text(if ui.installing {
                                    "componentsInstalling"
                                } else if has_managed {
                                    "componentsReinstallButton"
                                } else {
                                    "componentsInstallButton"
                                })
                                .to_owned(),
                            ButtonVariant::Primary,
                            ui.installing,
                            cx,
                        )
                        .disabled(busy)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.install_component(kind, window, cx);
                            },
                        )),
                    )
                    .children(uninstall.map(|button| {
                        // 确认态只换按钮文字，卸载范围在悬停提示里说明。
                        let hint = SharedString::from(
                            translator
                                .text_with("componentsUninstallConfirmMsg", &[("name", title)]),
                        );
                        div()
                            .id(("component-uninstall-hint", slot))
                            .tooltip(move |window, cx| tooltip_view(hint.clone(), window, cx))
                            .child(button)
                    }))
                    .child(releases),
                cx,
            ))
    }

    /// 下载进度：切换来源时仍然可见。
    fn render_progress(&self, kind: ComponentKind, frame: Frame<'_>) -> Div {
        let Frame {
            translator,
            tokens,
            extended,
            ..
        } = frame;
        let slot = component_slot(kind);
        let ui = &self.components[slot];
        let fraction = (ui.total_bytes > 0)
            .then(|| (ui.downloaded_bytes as f64 / ui.total_bytes as f64).clamp(0., 1.));
        let text = match fraction {
            Some(fraction) => format!(
                "{:.1}%  {} / {}",
                fraction * 100.,
                format_bytes(ui.downloaded_bytes),
                format_bytes(ui.total_bytes)
            ),
            None => format!(
                "{} · {}",
                format_bytes(ui.downloaded_bytes),
                translator.text("componentsInstallUnknownSize")
            ),
        };
        v_flex()
            .w_full()
            .gap(tokens.spacing.xs)
            .child(
                Progress::new(("component-progress", slot))
                    .w_full()
                    .color(tokens.colors.primary)
                    .loading(fraction.is_none())
                    .value(fraction.map_or(0., |fraction| (fraction * 100.) as f32)),
            )
            .child(
                ui::meta_text(text, frame)
                    .font_features(tabular_numbers())
                    .text_size(extended.caption.size),
            )
    }

    fn fetch_versions(&mut self, kind: ComponentKind, window: &mut Window, cx: &mut Context<Self>) {
        let slot = component_slot(kind);
        let ui = &mut self.components[slot];
        if ui.versions_loading {
            return;
        }
        ui.versions_requested = true;
        ui.versions_loading = true;
        ui.versions_error = None;
        let future = self.controller.component_versions(kind);
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await.and_then(|value| {
                serde_json::from_value::<ComponentVersions>(value).map_err(|_| protocol_error())
            });

            let Ok(()) = this.update(cx, |this, cx| {
                let message = result
                    .as_ref()
                    .err()
                    .map(|error| error_text(this.translator.read(cx), error));
                let ui = &mut this.components[slot];
                ui.versions_loading = false;
                match result {
                    Ok(versions) => {
                        ui.versions = versions.versions;
                        ui.latest_stable = versions.latest_stable;
                        let selected_known = ui
                            .selected_version
                            .as_ref()
                            .is_some_and(|selected| ui.versions.contains(selected));
                        if !selected_known {
                            ui.selected_version = if ui.latest_stable.is_empty() {
                                ui.versions.first().cloned()
                            } else {
                                Some(ui.latest_stable.clone())
                            };
                        }
                    }
                    Err(_) => ui.versions_error = message,
                }
                cx.notify();
            }) else {
                // 扩展视图已释放，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }

    fn install_component(
        &mut self,
        kind: ComponentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = component_slot(kind);
        let ui = &mut self.components[slot];
        if ui.install_pending || ui.uninstalling {
            return;
        }
        ui.install_pending = true;
        ui.installing = true;
        ui.downloaded_bytes = 0;
        ui.total_bytes = 0;
        ui.last_result = None;
        let version = ui
            .selected_version
            .clone()
            .filter(|version| !version.is_empty());
        let future = self.controller.install_component(kind, version);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                let ui = &mut this.components[slot];
                ui.install_pending = false;
                ui.installing = false;
                let last_result = ui.last_result.take();
                this.finish_component_op(kind, false, result, last_result, window, cx);
                cx.notify();
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    fn uninstall_component(
        &mut self,
        kind: ComponentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = component_slot(kind);
        let ui = &mut self.components[slot];
        if ui.uninstalling || ui.install_pending {
            return;
        }
        ui.uninstalling = true;
        let future = self.controller.uninstall_component(kind);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await;

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.components[slot].uninstalling = false;
                this.finish_component_op(kind, true, result, None, window, cx);
                cx.notify();
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    fn finish_component_op(
        &mut self,
        kind: ComponentKind,
        uninstall: bool,
        result: Result<serde_json::Value, RpcErrorData>,
        last_result: Option<(bool, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let translator = self.translator.read(cx);
        let name = translator.text(title_key(kind)).to_owned();
        match result {
            Ok(_) => {
                let key = if uninstall {
                    "componentsUninstallSuccess"
                } else {
                    "componentsInstallSuccess"
                };
                let message = translator.text_with(key, &[("name", &name)]);
                self.toast_success(message, window, cx);
            }
            Err(error) => {
                // 引擎推送的结果携带真实错误说明；RPC 错误只有错误码。
                let detail = match last_result {
                    Some((false, message)) if !message.is_empty() => message,
                    _ => error_text(translator, &error),
                };
                let key = if uninstall {
                    "componentsUninstallFailed"
                } else {
                    "componentsInstallFailed"
                };
                let message = translator.text_with(key, &[("message", &detail)]);
                self.toast_error(message, window, cx);
            }
        }
    }

    fn save_manual_path_from_input(
        &mut self,
        kind: ComponentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = component_slot(kind);
        let Some(input) = &self.components[slot].path_input else {
            return;
        };
        let path = input.read(cx).value().trim().to_owned();
        self.save_manual_path(kind, path, window, cx);
    }

    fn clear_manual_path(
        &mut self,
        kind: ComponentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = component_slot(kind);
        if let Some(input) = &self.components[slot].path_input {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        let was_saving = self.components[slot].saving_path;
        self.save_manual_path(kind, String::new(), window, cx);
        let ui = &mut self.components[slot];
        if !was_saving && ui.saving_path {
            ui.clearing_path = true;
        }
    }

    /// 写手动路径（空串 = 清除）；成功后用新配置修订号更新控制器并重新探测组件状态。
    pub(crate) fn save_manual_path(
        &mut self,
        kind: ComponentKind,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = component_slot(kind);
        let ui = &mut self.components[slot];
        if ui.saving_path {
            return;
        }
        if path == self.controller.manual_path(kind) {
            return;
        }
        ui.saving_path = true;
        ui.path_synced.clone_from(&path);
        let future = self.controller.set_manual_path(kind, path);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = future.await.and_then(|value| {
                serde_json::from_value::<DaemonConfigSnapshot>(value).map_err(|_| protocol_error())
            });

            let Ok(()) = this.update_in(cx, |this, window, cx| {
                this.components[slot].saving_path = false;
                this.components[slot].clearing_path = false;
                match result {
                    Ok(config) => {
                        this.controller.apply_config(&config);
                        this.refresh_component_status(kind, window, cx);
                    }
                    Err(error) => {
                        let message = error_text(this.translator.read(cx), &error);
                        this.toast_error(message, window, cx);
                    }
                }
                cx.notify();
            }) else {
                // 对话框或窗口已释放，停止回写异步结果。
                return;
            };
        })
        .detach();
    }

    fn refresh_component_status(
        &mut self,
        kind: ComponentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let future = self.controller.component_status(kind);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(value) = future.await else {
                return;
            };
            let Ok(status) = serde_json::from_value::<ComponentStatusDto>(value) else {
                return;
            };

            let Ok(()) = this.update(cx, |this, cx| {
                this.controller.apply_component_status(status);
                cx.notify();
            }) else {
                // 扩展视图已释放，结束回调，不再更新状态。
                return;
            };
        })
        .detach();
    }
}

fn protocol_error() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::ProtocolIncompatible, false)
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{ComponentKind, PathStyle};
    use fluxdown_ui_i18n::I18nCatalog;

    use super::{format_bytes, path_hint_key};

    #[test]
    fn format_bytes_scales_by_1024() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(-5), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(12 * 1024 * 1024 + 300 * 1024), "12.3 MB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.0 GB");
    }

    #[test]
    fn manual_path_hints_use_the_target_platform_path_style() {
        let catalog = I18nCatalog::load_embedded().expect("embedded translations");
        for locale in ["en", "zh"] {
            let translator = catalog.translator(locale);
            for (platform, style) in [
                ("windows", PathStyle::Windows),
                ("macos", PathStyle::Posix),
                ("linux", PathStyle::Posix),
            ] {
                for (kind, executable) in [
                    (ComponentKind::Ffmpeg, "ffmpeg"),
                    (ComponentKind::Ytdlp, "yt-dlp"),
                ] {
                    let hint = translator.text(path_hint_key(kind, platform));
                    let path = hint
                        .split_whitespace()
                        .find(|part| style.is_absolute(part))
                        .unwrap_or_else(|| panic!("{locale}/{platform}: {hint}"));
                    let filename = path.rsplit(['/', '\\']).next().expect("executable name");
                    if style == PathStyle::Windows {
                        assert_eq!(filename, format!("{executable}.exe"));
                    } else {
                        assert_eq!(filename, executable);
                        assert!(!path.contains('\\'));
                    }
                }
            }
        }
    }
}
