//! 插件详情面板：从窗口右侧滑入，合并详情、设置、登录、授权与操作记录。
//!
//! 外层仍是一个对话框（Esc / 点击外部关闭、焦点进入与还原、插件视图的 `ctx.close()` 与卸载跟随
//! 都沿用对话框语义），对话框表面透明，面板靠右贴边并自行横向滑入滑出。滑动帧只重建
//! [`PanelShell`]，面板正文复用上一帧。

use std::rc::Rc;

use fluxdown_protocol::MarketEntryDto;
use fluxdown_ui_components::{
    ButtonVariant, button, check_row, dialog_scroll_body, level_transition, loading_button,
    segmented_tabs, tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, WeakEntity, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, WindowExt as _, dialog::DialogEntrance, h_flex, v_flex};

use super::{
    confirm_button::ConfirmButton,
    plugin_audit::PluginAudit,
    plugin_auth::PluginAuthDialog,
    plugin_consent::{ConsentAction, ConsentRequest, ConsentSection, needs_acknowledge},
    plugin_detail::DetailBody,
    plugin_settings::PluginSettingsTabs,
};
use crate::{
    ExtensionsView,
    market::market_action,
    pages::{Frame, market_page::market_action_button, private_plugins::expiry_date},
    ui,
};

/// 面板宽度（随字号缩放的基准值）。
const PANEL_WIDTH: f32 = 480.;
/// 插件视图（登录）在面板里的高度。
const PLUGIN_VIEW_HEIGHT: f32 = 420.;

/// 面板展示的对象。
pub(crate) enum PanelTarget {
    /// 已安装插件的 identity。
    Installed(String),
    /// 市场 / 专属目录条目。
    Market(Box<MarketEntryDto>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanelTab {
    Overview,
    Settings,
    Auth,
    Activity,
}

impl PanelTab {
    fn label_key(self) -> &'static str {
        match self {
            Self::Overview => "pluginPanelOverview",
            Self::Settings => "pluginSettingsTooltip",
            Self::Auth => "pluginAuthButton",
            Self::Activity => "pluginActivityTitle",
        }
    }
}

/// 打开面板的请求。
pub(crate) struct PanelRequest {
    pub target: PanelTarget,
    pub tab: PanelTab,
    /// 授权 / 安装前确认；`Some` 时底栏换成「我已了解 / 取消 / 确认」。
    pub consent: Option<(ConsentRequest, ConsentAction)>,
    /// 底栏卸载按钮直接处于确认态（从列表的卸载图标进入）。
    pub arm_uninstall: bool,
}

/// 登录分区：插件自绘视图，或固定登录流程（`session` 用于关闭时取消登录会话）。
pub(crate) struct AuthSection {
    pub view: AnyView,
    pub session: Option<Entity<PluginAuthDialog>>,
}

/// 构造面板所需的已备好部件（避免在构造期读取正在更新中的页面实体）。
pub(crate) struct PanelParts {
    pub identity: String,
    pub market: Option<Box<MarketEntryDto>>,
    pub detail: Entity<DetailBody>,
    pub consent: Option<Entity<ConsentSection>>,
    pub tabs: Vec<PanelTab>,
    pub tab: PanelTab,
    pub settings: Option<Entity<PluginSettingsTabs>>,
    pub auth: Option<AuthSection>,
    pub activity: Option<Entity<PluginAudit>>,
    pub arm_uninstall: bool,
}

pub(crate) struct PluginPanel {
    view: WeakEntity<ExtensionsView>,
    shell: WeakEntity<PanelShell>,
    translator: Entity<Translator>,
    parts: PanelParts,
    _subscriptions: Vec<Subscription>,
    /// 懒创建分区的订阅（设置页签与表单）。
    section_subscriptions: Vec<Subscription>,
}

impl PluginPanel {
    pub(crate) fn create(
        view: &Entity<ExtensionsView>,
        translator: Entity<Translator>,
        parts: PanelParts,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let mut subscriptions = vec![
                cx.observe(view, |_, _, cx| cx.notify()),
                cx.observe(&parts.detail, |_, _, cx| cx.notify()),
                cx.observe(&translator, |_, _, cx| cx.notify()),
            ];
            if let Some(consent) = &parts.consent {
                subscriptions.push(cx.observe(consent, |_, _, cx| cx.notify()));
            }
            let mut this = Self {
                view: view.downgrade(),
                shell: WeakEntity::new_invalid(),
                translator,
                parts,
                _subscriptions: subscriptions,
                section_subscriptions: Vec::new(),
            };
            this.observe_settings(cx);
            this
        })
    }

    fn observe_settings(&mut self, cx: &mut Context<Self>) {
        let Some(tabs) = &self.parts.settings else {
            return;
        };
        let mut subscriptions = vec![cx.observe(tabs, |_, _, cx| cx.notify())];
        if let Some(form) = tabs.read(cx).form() {
            subscriptions.push(cx.observe(&form, |_, _, cx| cx.notify()));
        }
        self.section_subscriptions = subscriptions;
    }

    /// 授权或设置保存在途：不允许关闭。
    fn locked(&self, cx: &App) -> bool {
        self.parts
            .consent
            .as_ref()
            .is_some_and(|consent| consent.read(cx).granting)
            || self
                .parts
                .settings
                .as_ref()
                .is_some_and(|tabs| tabs.read(cx).is_saving(cx))
    }

    fn select_tab(&mut self, tab: PanelTab, window: &mut Window, cx: &mut Context<Self>) {
        let identity = self.parts.identity.clone();
        let view = self.view.clone();
        match tab {
            PanelTab::Overview => {}
            PanelTab::Settings if self.parts.settings.is_none() => {
                let Ok(settings) = view.update(cx, |view, cx| {
                    view.build_settings_section(&identity, window, cx)
                }) else {
                    return;
                };
                self.parts.settings = settings;
                self.observe_settings(cx);
            }
            PanelTab::Auth if self.parts.auth.is_none() => {
                let Ok(auth) = view.update(cx, |view, cx| {
                    view.build_auth_section(&identity, window, cx)
                }) else {
                    return;
                };
                self.parts.auth = auth;
            }
            PanelTab::Activity if self.parts.activity.is_none() => {
                let Ok(activity) =
                    view.update(cx, |view, cx| view.build_activity_section(&identity, cx))
                else {
                    return;
                };
                self.parts.activity = Some(activity);
            }
            PanelTab::Settings | PanelTab::Auth | PanelTab::Activity => {}
        }
        self.parts.tab = tab;
        cx.notify();
    }

    fn render_header(&self, frame: Frame<'_>, cx: &App) -> impl IntoElement {
        let detail = &self.parts.detail.read(cx).detail;
        let tokens = frame.tokens;
        let glyph = ui::plugin_glyph(
            &detail.name,
            &detail.description,
            &detail.tags,
            &detail.permissions,
            detail.dev_mode,
        );
        let shell = self.shell.clone();
        h_flex()
            .w_full()
            .flex_none()
            .items_start()
            .gap(tokens.spacing.md)
            .px(tokens.spacing.lg)
            .pt(tokens.spacing.lg)
            .child(ui::tile(
                glyph,
                active_theme(cx).density().control * 1.6,
                false,
                frame,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(tokens.spacing.xs)
                    .child(ui::title_text(detail.name.clone(), frame).truncate())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(tokens.spacing.sm)
                            .when(!detail.version.is_empty(), |this| {
                                this.child(ui::meta_text(format!("v{}", detail.version), frame))
                            })
                            .child(ui::risk_chip("plugin-panel-risk", &detail.risk, frame))
                            .children(detail.yanked_label.clone().map(|label| {
                                ui::tone_pill(label, tokens.colors.destructive, frame)
                            })),
                    ),
            )
            .child(
                ui::action_icon(
                    "plugin-panel-close",
                    gpui_component::IconName::Close,
                    frame.translator.text("close").to_owned(),
                    frame,
                    cx,
                )
                .on_click(move |_, window, cx| dismiss(&shell, window, cx)),
            )
    }

    fn render_body(&self, frame: Frame<'_>, cx: &App) -> Option<AnyElement> {
        let tokens = frame.tokens;
        match self.parts.tab {
            PanelTab::Overview => Some(
                dialog_scroll_body(
                    "plugin-panel-overview",
                    None,
                    v_flex()
                        .w_full()
                        .gap(tokens.spacing.md)
                        .pb(tokens.spacing.md)
                        .children(self.parts.consent.clone())
                        .child(self.parts.detail.clone()),
                    cx,
                )
                .into_any_element(),
            ),
            PanelTab::Settings => self.parts.settings.clone().map(|tabs| {
                dialog_scroll_body(
                    "plugin-panel-settings",
                    None,
                    v_flex().w_full().pb(tokens.spacing.md).child(tabs),
                    cx,
                )
                .into_any_element()
            }),
            PanelTab::Auth => self.parts.auth.as_ref().map(|auth| {
                let custom = auth.session.is_none();
                div()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .pb(tokens.spacing.md)
                    .when(custom, |this| {
                        this.h(active_theme(cx).text_extent(PLUGIN_VIEW_HEIGHT))
                            .overflow_hidden()
                    })
                    .child(auth.view.clone())
                    .into_any_element()
            }),
            PanelTab::Activity => self.parts.activity.clone().map(|audit| {
                dialog_scroll_body(
                    "plugin-panel-activity",
                    None,
                    v_flex().w_full().pb(tokens.spacing.md).child(audit),
                    cx,
                )
                .into_any_element()
            }),
        }
    }

    fn render_footer(&self, frame: Frame<'_>, cx: &App) -> AnyElement {
        let tokens = frame.tokens;
        let footer = h_flex()
            .w_full()
            .flex_none()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap(tokens.spacing.sm)
            .px(tokens.spacing.lg)
            .py(tokens.spacing.md);
        let text = |key: &str| SharedString::from(frame.translator.text(key).to_owned());
        if let Some(consent) = &self.parts.consent {
            let state = consent.read(cx);
            let granting = state.granting;
            let shell = self.shell.clone();
            let confirm = consent.clone();
            let toggle = consent.clone();
            return footer
                .when(needs_acknowledge(&state.request.risk), |this| {
                    this.child(div().mr_auto().child(check_row(
                        "plugin-consent-ack",
                        state.acknowledged,
                        text("pluginConsentAcknowledge"),
                        move |checked, _, cx| {
                            toggle.update(cx, |this, cx| {
                                this.acknowledged = checked;
                                cx.notify();
                            });
                        },
                        cx,
                    )))
                })
                .child(
                    button(
                        "plugin-consent-cancel",
                        text("cancel"),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .disabled(granting)
                    .on_click(move |_, window, cx| dismiss(&shell, window, cx)),
                )
                .child(
                    loading_button(
                        "plugin-consent-ok",
                        state.request.ok_label.clone(),
                        ButtonVariant::Primary,
                        granting,
                        cx,
                    )
                    .disabled(!state.can_confirm())
                    .on_click(move |_, window, cx| {
                        confirm.update(cx, |this, cx| this.confirm(window, cx));
                    }),
                )
                .into_any_element();
        }
        if self.parts.tab == PanelTab::Settings
            && let Some(form) = self
                .parts
                .settings
                .as_ref()
                .and_then(|tabs| tabs.read(cx).active_form())
        {
            let saving = form.read(cx).is_saving();
            return footer
                .child(
                    loading_button(
                        "plugin-settings-save",
                        text(if saving {
                            "pluginSettingsSaving"
                        } else {
                            "pluginSettingsSaveButton"
                        }),
                        ButtonVariant::Primary,
                        saving,
                        cx,
                    )
                    .on_click(move |_, window, cx| {
                        form.update(cx, |form, cx| form.submit(window, cx));
                    }),
                )
                .into_any_element();
        }
        let Some(view) = self.view.upgrade() else {
            return footer.into_any_element();
        };
        let page = view.read(cx);
        let identity = self.parts.identity.clone();
        let shell = self.shell.clone();
        if let Some(entry) = &self.parts.market {
            let action = market_action(
                entry,
                page.controller.plugin(&identity),
                page.controller.host_version(),
            );
            let pending = page.plugins.market.pending.contains(&entry.plugin_id);
            let expiry = expiry_date(entry.expires_at.as_deref()).map(|date| {
                frame
                    .translator
                    .text_with("privatePluginExpires", &[("date", &date)])
            });
            let target = entry.as_ref().clone();
            let view = view.downgrade();
            return footer
                .children(expiry.map(|expiry| ui::meta_text(expiry, frame).mr_auto()))
                .child(
                    market_action_button("plugin-panel-install", entry, action, pending, frame, cx)
                        .on_click(move |_, window, cx| {
                            dismiss(&shell, window, cx);
                            let Ok(()) = view.update(cx, |view, cx| {
                                view.request_market_install(target.clone(), window, cx);
                            }) else {
                                // 页面已释放，结束回调。
                                return;
                            };
                        }),
                )
                .into_any_element();
        }
        let busy = frame.stale || page.plugins.busy.contains(&identity);
        let detail = self.parts.detail.clone();
        let view = view.downgrade();
        let uninstall = ConfirmButton::new(
            SharedString::from(format!("plugin-panel-uninstall-{identity}")),
            text("pluginUninstallTooltip"),
            text("pluginConfirmUninstall"),
            Rc::new(move |window, cx| {
                let Ok(()) = view.update(cx, |view, cx| {
                    view.uninstall_plugin(identity.clone(), window, cx);
                }) else {
                    // 页面已释放，结束回调。
                    return;
                };
                dismiss(&shell, window, cx);
            }),
        )
        .armed(self.parts.arm_uninstall)
        .disabled(busy);
        footer
            .child(
                div().mr_auto().child(
                    button(
                        "plugin-panel-feedback",
                        text("plugFeedbackTitle"),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .on_click(move |_, window, cx| {
                        detail.update(cx, |detail, cx| detail.open_feedback(window, cx));
                    }),
                ),
            )
            .child({
                let hint = SharedString::from(frame.translator.text_with(
                    "pluginUninstallMsg",
                    &[("name", &self.parts.detail.read(cx).detail.name)],
                ));
                div()
                    .id("plugin-panel-uninstall-hint")
                    .tooltip(move |window, cx| tooltip_view(hint.clone(), window, cx))
                    .child(uninstall)
            })
            .into_any_element()
    }
}

impl Render for PluginPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = active_theme(cx);
        let stale = self
            .view
            .upgrade()
            .is_some_and(|view| view.read(cx).controller.is_stale());
        let frame = Frame {
            translator: self.translator.read(cx),
            tokens: theme.tokens(),
            extended: theme.extended(),
            components: theme.components(),
            stale,
        };
        let tokens = frame.tokens;
        let tabs = (self.parts.tabs.len() > 1).then(|| {
            let labels = self
                .parts
                .tabs
                .iter()
                .map(|tab| SharedString::from(frame.translator.text(tab.label_key()).to_owned()))
                .collect::<Vec<_>>();
            let selected = self
                .parts
                .tabs
                .iter()
                .position(|tab| *tab == self.parts.tab)
                .unwrap_or(0);
            let panel = cx.entity();
            let available = self.parts.tabs.clone();
            h_flex()
                .w_full()
                .flex_none()
                .px(tokens.spacing.lg)
                .child(segmented_tabs(
                    "plugin-panel-tabs",
                    labels,
                    selected,
                    move |index, window, cx| {
                        if let Some(tab) = available.get(index).copied() {
                            panel.update(cx, |this, cx| this.select_tab(tab, window, cx));
                        }
                    },
                    cx,
                ))
        });
        let body = self.render_body(frame, cx).map(|body| {
            fluxdown_ui_components::slide_in(
                ("plugin-panel-body", self.parts.tab as usize),
                fluxdown_ui_components::SlideFrom::Below,
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .px(tokens.spacing.lg)
                    .child(body),
                cx,
            )
        });
        v_flex()
            .size_full()
            .min_h_0()
            .gap(tokens.spacing.md)
            .child(self.render_header(frame, cx))
            .children(tabs)
            .child(div().flex().flex_col().flex_1().min_h_0().children(body))
            .child(
                v_flex()
                    .w_full()
                    .flex_none()
                    .child(ui::divider(frame))
                    .child(self.render_footer(frame, cx)),
            )
    }
}

/// 透明对话框里的右侧滑动容器；左侧空白区即「点击外部关闭」。
pub(crate) struct PanelShell {
    panel: Entity<PluginPanel>,
    entered: bool,
    closing: bool,
}

impl PanelShell {
    /// 开始滑出；授权或保存在途时拒绝。返回是否应当关闭对话框。
    fn start_closing(&mut self, cx: &mut Context<Self>) -> bool {
        let panel = self.panel.read(cx);
        if self.closing || panel.locked(cx) {
            return false;
        }
        if let Some(session) = panel
            .parts
            .auth
            .as_ref()
            .and_then(|auth| auth.session.clone())
        {
            session.update(cx, |session, cx| session.cancel_session(cx));
        }
        self.closing = true;
        cx.notify();
        true
    }
}

/// 从面板内部的控件关闭面板。
fn dismiss(shell: &WeakEntity<PanelShell>, window: &mut Window, cx: &mut App) {
    let Ok(close) = shell.update(cx, |shell, cx| shell.start_closing(cx)) else {
        return;
    };
    if close {
        window.close_dialog(cx);
    }
}

impl Render for PanelShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.entered {
            cx.on_next_frame(window, |this, _, cx| {
                this.entered = true;
                cx.notify();
            });
        }
        let target = if self.entered && !self.closing {
            1.
        } else {
            0.
        };
        let progress = level_transition("plugin-panel-slide", target, window, cx);
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let width = theme.text_extent(PANEL_WIDTH);
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .h_full()
            .child(
                div()
                    .id("plugin-panel-outside")
                    .flex_1()
                    .h_full()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if this.start_closing(cx) {
                                window.close_dialog(cx);
                            }
                        }),
                    ),
            )
            .child(
                div()
                    .relative()
                    .left(width * (1. - progress))
                    .opacity(progress)
                    .w(width)
                    .max_w_full()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(tokens.radius.lg)
                    .border(theme.extended().stroke.thin)
                    .border_color(tokens.colors.border)
                    .bg(tokens.colors.background)
                    .text_color(tokens.colors.foreground)
                    .child(self.panel.clone()),
            )
    }
}

/// 打开面板。
pub(crate) fn open_panel_dialog(panel: Entity<PluginPanel>, window: &mut Window, cx: &mut App) {
    let shell = cx.new(|_| PanelShell {
        panel: panel.clone(),
        entered: false,
        closing: false,
    });
    panel.update(cx, |panel, _| panel.shell = shell.downgrade());
    window.open_dialog(cx, move |dialog, window, cx| {
        let margin = cx.theme().spacing_tokens().lg;
        let viewport = window.viewport_size();
        let cancel = shell.clone();
        let content = shell.clone();
        dialog
            .entrance(DialogEntrance::Fade)
            .close_button(false)
            .margin_top(margin)
            .w(viewport.width)
            .h(viewport.height)
            .p_0()
            .border_0()
            .shadow_none()
            .bg(gpui::transparent_black())
            .on_cancel(move |_, _, cx| cancel.update(cx, |shell, cx| shell.start_closing(cx)))
            .content(move |root, _, _| root.min_h_0().h_full().child(content.clone()))
    });
}
