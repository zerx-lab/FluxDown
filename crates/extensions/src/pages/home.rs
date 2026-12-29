//! 插件首页：三个子页入口、待用户决定的事项、已安装列表、专属插件与「高级」区。
//!
//! 插件行固定三层：名称与版本、描述、状态与权限；操作在右侧，提示条在行下方。

use std::{collections::HashMap, time::Instant};

use fluxdown_protocol::{MarketEntryDto, PluginDto};
use fluxdown_ui_components::{
    Branch, BranchStyle, BranchTips, ButtonVariant, FluxIcon, button, card, input_with_action,
    loading_button, loading_icon_button, tooltip_view,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, Context, Div, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{Disableable as _, Icon, Sizable as _, h_flex, switch::Switch, v_flex};

use super::{
    Frame, managed_components::title_key, plugins::has_pending_consent,
    resolver_conflicts::AskCard, sync_consent,
};
use crate::{
    ExtensionsPage, ExtensionsView,
    components::{
        panel::{PanelRequest, PanelTab, PanelTarget},
        plugin_detail::yanked_label,
    },
    controller::{COMPONENT_KINDS, component_summary},
    market::{available_update, installed_version_yanked, is_private_install},
    plugin_detail_text, ui,
};

/// 插件行与卡片图标块的边长（随字号缩放的基准值）。
const TILE_SIZE: f32 = 34.;
/// 子页入口卡的最小宽度：放不下三张时换行。
const HUB_MIN_WIDTH: f32 = 180.;

/// 已安装行的渲染数据。
struct InstalledRow<'a> {
    plugin: &'a PluginDto,
    update: Option<&'a MarketEntryDto>,
    yanked: Option<&'a str>,
}

impl ExtensionsView {
    pub(crate) fn render_home(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // 市场目录决定「可更新 / 已撤回」提示，首页也需要加载。
        self.ensure_market_loaded(window, cx);
        self.ensure_private_loaded(window, cx);
        self.ensure_sync_consent(cx);
        self.ensure_site_defaults_loaded(window, cx);
        let private_query = self.private_query(window, cx);

        let now = Instant::now();
        let cards = self.ask_cards(cx);
        self.plugins
            .conflict_cards
            .sync(&cards, |card| &card.site, Clone::clone, now);
        self.plugins.conflict_cards.tick(now, window, cx);
        {
            let plugins = self.controller.plugins();
            let waiting = self
                .plugins
                .sync_consent
                .waiting(self.controller.sync_status());
            let ordered = sync_consent::display_order(plugins, waiting)
                .into_iter()
                .map(|index| &plugins[index])
                .collect::<Vec<_>>();
            self.plugins.rows.sync(
                &ordered,
                |plugin| plugin.identity.as_str(),
                |plugin| (*plugin).clone(),
                now,
            );
            self.plugins.rows.tick(now, window, cx);
        }

        let theme = active_theme(cx);
        let frame = Frame {
            translator: self.translator.read(cx),
            tokens: theme.tokens(),
            extended: theme.extended(),
            components: theme.components(),
            stale: self.controller.is_stale(),
        };
        let Frame {
            translator, tokens, ..
        } = frame;
        let plugins = self.controller.plugins();
        let market = &self.plugins.market;
        let private = &self.plugins.private;
        let catalog_by_id = market
            .catalog
            .iter()
            .map(|entry| (entry.plugin_id.as_str(), entry))
            .collect::<HashMap<_, _>>();
        let private_by_id = private
            .catalog()
            .iter()
            .map(|entry| (entry.plugin_id.as_str(), entry))
            .collect::<HashMap<_, _>>();
        let waiting = self
            .plugins
            .sync_consent
            .waiting(self.controller.sync_status());
        let waiting_count = sync_consent::waiting_count(plugins, waiting);
        let rows = sync_consent::display_order(plugins, waiting)
            .into_iter()
            .map(|index| {
                let plugin = &plugins[index];
                // 私有商店安装的插件只对账私有目录（更新 / 撤回），公开目录对它不可见。
                let id = plugin.identity.as_str();
                let yanked_source: &[MarketEntryDto] = if is_private_install(plugin) {
                    private.entries()
                } else {
                    &market.entries
                };
                InstalledRow {
                    plugin,
                    update: available_update(
                        plugin,
                        catalog_by_id.get(id).copied(),
                        private_by_id.get(id).copied(),
                        self.controller.host_version(),
                    ),
                    yanked: installed_version_yanked(yanked_source, plugin),
                }
            })
            .collect::<Vec<_>>();
        let updates = rows.iter().filter(|row| row.update.is_some()).count();
        let installed_by_id = plugins
            .iter()
            .map(|plugin| (plugin.identity.as_str(), plugin))
            .collect::<HashMap<_, _>>();

        let ask_live = cards.iter().map(|ask| {
            (
                SharedString::from(ask.site.clone()),
                self.render_ask_card(ask, frame, cx),
            )
        });
        let ask_cards = self.plugins.conflict_cards.compose(
            ask_live,
            |ask: &AskCard| self.render_ask_card(ask, frame, cx),
            now,
            cx,
        );
        let installed_live = rows.iter().map(|row| {
            (
                SharedString::from(row.plugin.identity.clone()),
                self.render_plugin_row(row, frame, cx),
            )
        });
        let installed = self.plugins.rows.compose(
            installed_live,
            |plugin| departed_plugin_row(plugin, frame, cx),
            now,
            cx,
        );
        let count = rows.len();

        v_flex()
            .w_full()
            .gap(tokens.spacing.md)
            .child(self.render_hubs(updates, frame, cx))
            .children(
                (!ask_cards.is_empty())
                    .then(|| v_flex().w_full().gap(tokens.spacing.sm).children(ask_cards)),
            )
            .children(self.render_conflict_notes(frame, cx))
            .when(waiting_count > 0, |this| {
                this.child(ui::notice(
                    frame.extended.colors.warning,
                    translator.text_with(
                        "syncConsentPendingHint",
                        &[("count", &waiting_count.to_string())],
                    ),
                    None,
                    frame,
                ))
            })
            .children(
                self.install_error()
                    .map(|error| self.render_failure(error, None, frame, cx)),
            )
            .child(ui::section_header(
                translator.text("pluginSectionInstalled").to_owned(),
                Some(count),
                None,
                frame,
            ))
            .child(if installed.is_empty() {
                ui::empty_state(
                    FluxIcon::Package,
                    translator.text("pluginsEmpty").to_owned(),
                    None,
                    frame,
                )
                .into_any_element()
            } else {
                ui::list_card(installed, frame, cx).into_any_element()
            })
            .children(self.render_private_plugins(&installed_by_id, &private_query, frame, cx))
            .child(
                v_flex()
                    .w_full()
                    .gap(tokens.spacing.sm)
                    .child(ui::section_header(
                        translator.text("settingsGroupAdvanced").to_owned(),
                        None,
                        None,
                        frame,
                    ))
                    .child(self.render_advanced(frame, cx)),
            )
    }

    /// 「插件市场 / 默认插件 / 组件」入口卡，副标题是各自当前状态。
    fn render_hubs(&self, updates: usize, frame: Frame<'_>, cx: &Context<Self>) -> Div {
        let translator = frame.translator;
        let market_status = if updates > 0 {
            translator.text_with("pluginHubMarketUpdates", &[("count", &updates.to_string())])
        } else {
            translator.text("pluginHubMarketDesc").to_owned()
        };

        let defaults = &self.plugins.site_defaults;
        let sites_status = if !defaults.loaded && defaults.entries.is_empty() {
            translator.text("pluginHubSitesDesc").to_owned()
        } else {
            let sites = defaults.entries.len();
            let pending = defaults
                .entries
                .iter()
                .filter(|entry| entry.automatic)
                .count();
            match (sites, pending) {
                (0, _) => translator.text("pluginHubSitesEmpty").to_owned(),
                (_, 0) => {
                    translator.text_with("pluginHubSitesCount", &[("count", &sites.to_string())])
                }
                _ => translator.text_with(
                    "pluginHubSitesPending",
                    &[
                        ("count", &sites.to_string()),
                        ("pending", &pending.to_string()),
                    ],
                ),
            }
        };

        let mut checking = false;
        let mut missing = Vec::new();
        for kind in COMPONENT_KINDS {
            match self.controller.component(kind).map(component_summary) {
                Some(status) if status.source == "none" => {
                    missing.push(translator.text(title_key(kind)).to_owned());
                }
                Some(_) => {}
                None => checking = true,
            }
        }
        let parts_status = if !missing.is_empty() {
            translator.text_with("pluginHubPartsMissing", &[("names", &missing.join(" / "))])
        } else if checking {
            translator.text("componentsStatusLoading").to_owned()
        } else {
            translator.text("pluginHubPartsReady").to_owned()
        };

        let hubs = [
            (
                ExtensionsPage::Market,
                "plugin-hub-market",
                FluxIcon::Package,
                "marketSectionTitle",
                market_status,
            ),
            (
                ExtensionsPage::Sites,
                "plugin-hub-sites",
                FluxIcon::Globe,
                "pluginHubSites",
                sites_status,
            ),
            (
                ExtensionsPage::Components,
                "plugin-hub-parts",
                FluxIcon::Box,
                "settingsCatComponents",
                parts_status,
            ),
        ];
        let min_width = active_theme(cx).text_extent(HUB_MIN_WIDTH);
        let size = active_theme(cx).text_extent(TILE_SIZE);
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(frame.tokens.spacing.md)
            .children(hubs.map(|(page, id, icon, title, status)| {
                let status = SharedString::from(status);
                card(cx)
                    .id(id)
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w(min_width)
                    .items_center()
                    .gap(frame.tokens.spacing.sm)
                    .p(frame.tokens.spacing.md)
                    .cursor_pointer()
                    .child(ui::card_layer(frame))
                    .child(ui::tile(icon, size, false, frame))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(ui::title_text(translator.text(title).to_owned(), frame))
                            .child(ui::truncated_meta("status", status, frame)),
                    )
                    .child(
                        Icon::new(FluxIcon::ChevronRight)
                            .with_size(gpui_component::Size::Size(frame.extended.icon.sm))
                            .text_color(frame.extended.colors.text_tertiary),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.show_page(page, cx)))
            }))
    }

    fn render_plugin_row(
        &self,
        row: &InstalledRow<'_>,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Frame {
            translator,
            tokens,
            extended,
            ..
        } = frame;
        let plugin = row.plugin;
        let destructive = tokens.colors.destructive;
        let warning = extended.colors.warning;
        let muted = tokens.colors.muted_foreground;
        let load_failed = plugin.load_status == "Failed";
        let consent_pending = !load_failed && has_pending_consent(plugin);
        let running = plugin.enabled && !load_failed && !consent_pending;

        let mut states = Vec::new();
        if load_failed {
            states.push((destructive, "pluginLoadStatusFailed"));
        }
        match plugin.disabled_reason.as_str() {
            "Manual" => states.push((muted, "pluginDisabledManual")),
            "CircuitBreaker" => states.push((destructive, "pluginDisabledCircuitBreaker")),
            "Revoked" => states.push((destructive, "pluginDisabledRevoked")),
            _ => {}
        }
        if consent_pending {
            states.push((warning, "pluginDisabledConsentRequired"));
        }
        if states.is_empty() {
            states.push(if plugin.enabled {
                (extended.colors.success, "pluginLoadStatusLoaded")
            } else {
                (muted, "pluginDisabledManual")
            });
        }

        let identity = plugin.identity.clone();
        let name = SharedString::from(plugin.name.clone());
        let name_target = identity.clone();
        let title = h_flex()
            .w_full()
            .items_center()
            .flex_wrap()
            .gap(tokens.spacing.sm)
            .child(
                div()
                    .id("name")
                    .min_w_0()
                    .cursor_pointer()
                    .hover(|style| style.underline())
                    .child(ui::title_text(name.clone(), frame))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_plugin(name_target.clone(), PanelTab::Overview, window, cx);
                    })),
            )
            .when(!plugin.version.is_empty(), |this| {
                this.child(
                    ui::meta_text(format!("v{}", plugin.version), frame)
                        .font_features(fluxdown_ui_components::tabular_numbers()),
                )
            })
            .when(is_private_install(plugin), |this| {
                this.child(ui::neutral_pill(
                    translator.text("privatePluginBadge").to_owned(),
                    frame,
                ))
            })
            .when(plugin.dev_mode, |this| {
                this.child(ui::neutral_pill(
                    translator.text("pluginDevModeBadge").to_owned(),
                    frame,
                ))
            });
        let meta =
            h_flex()
                .w_full()
                .items_center()
                .flex_wrap()
                .gap(tokens.spacing.sm)
                .children(states.into_iter().map(|(color, key)| {
                    ui::status_dot(color, translator.text(key).to_owned(), frame)
                }))
                .child(ui::risk_chip("risk", &plugin.risk, frame))
                .children(ui::homepage_link("homepage", &plugin.homepage, frame));
        let size = active_theme(cx).text_extent(TILE_SIZE);
        let glyph = ui::plugin_glyph(
            &plugin.name,
            &plugin.description,
            &[],
            &plugin.permissions,
            plugin.dev_mode,
        );
        let load_error = load_failed.then(|| {
            plugin
                .load_detail
                .as_ref()
                .and_then(|detail| plugin_detail_text(translator, detail))
                .unwrap_or_else(|| translator.text("pluginDiagnosticLoadFailed").to_owned())
        });

        div()
            .id(SharedString::from(format!("plugin-row:{identity}")))
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap(tokens.spacing.xs)
            .px(tokens.spacing.md)
            .py(tokens.spacing.sm)
            .child(ui::row_layer(frame))
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .flex_wrap()
                    .gap(tokens.spacing.md)
                    .child(ui::tile(glyph, size, !running, frame))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(active_theme(cx).text_extent(HUB_MIN_WIDTH))
                            .gap(tokens.spacing.xxs)
                            .child(title)
                            .when(!plugin.description.is_empty(), |this| {
                                this.child(ui::truncated_meta(
                                    "description",
                                    plugin.description.clone(),
                                    frame,
                                ))
                            })
                            .child(meta),
                    )
                    .child(self.render_row_actions(row, consent_pending, frame, cx)),
            )
            .children(load_error.map(|error| ui::notice(destructive, error, None, frame)))
            .children(
                self.reload_error(&plugin.identity).map(|error| {
                    self.render_failure(error, Some(plugin.identity.clone()), frame, cx)
                }),
            )
            .children(
                row.yanked
                    .and_then(|yanked| yanked_label(translator, yanked))
                    .map(|label| {
                        ui::notice(
                            destructive,
                            translator
                                .text_with("pluginInstalledVersionYanked", &[("label", &label)]),
                            None,
                            frame,
                        )
                    }),
            )
            .children(row.update.map(|entry| {
                let pending = self.plugins.market.pending.contains(&entry.plugin_id);
                let busy = frame.stale || self.plugins.busy.contains(&plugin.identity);
                let target = entry.clone();
                let action = loading_button(
                    "update",
                    translator
                        .text(if pending {
                            "marketUpdatingButton"
                        } else {
                            "marketUpdateButton"
                        })
                        .to_owned(),
                    ButtonVariant::Secondary,
                    pending,
                    cx,
                )
                .disabled(busy || pending)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.request_market_install(target.clone(), window, cx);
                }));
                ui::notice(
                    extended.colors.info,
                    translator.text_with("pluginUpdateAvailable", &[("version", &entry.version)]),
                    Some(action.into_any_element()),
                    frame,
                )
            }))
            .into_any_element()
    }

    /// 行右侧操作：授权 / 登录保留文字，其余为带提示的图标按钮，末尾是启用开关。
    fn render_row_actions(
        &self,
        row: &InstalledRow<'_>,
        consent_pending: bool,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> Div {
        let Frame {
            translator,
            tokens,
            stale,
            ..
        } = frame;
        let plugin = row.plugin;
        let identity = plugin.identity.clone();
        let busy = stale || self.plugins.busy.contains(&identity);
        let load_failed = plugin.load_status == "Failed";
        let has_settings =
            !load_failed && (!plugin.settings.is_empty() || self.settings_view(plugin).is_some());
        let reloading = self.is_reloading(&identity);

        h_flex()
            .flex_none()
            .gap(tokens.spacing.xs)
            .items_center()
            .when(consent_pending, |this| {
                let identity = identity.clone();
                this.child(
                    button(
                        "consent",
                        translator.text("pluginConsentButton").to_owned(),
                        ButtonVariant::Primary,
                        cx,
                    )
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(plugin) = this.controller.plugin(&identity).cloned() {
                            this.open_consent(plugin, window, cx);
                        }
                    })),
                )
            })
            .when(!load_failed && plugin.auth_supported, |this| {
                let identity = identity.clone();
                this.child(
                    button(
                        "auth",
                        translator.text("pluginAuthButton").to_owned(),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_plugin(identity.clone(), PanelTab::Auth, window, cx);
                    })),
                )
            })
            .when(plugin.dev_mode, |this| {
                let identity = identity.clone();
                let label = SharedString::from(translator.text("pluginReloadTooltip").to_owned());
                let hint = label.clone();
                this.child(
                    loading_icon_button(
                        "reload",
                        label,
                        row_icon(FluxIcon::RotateCw, frame),
                        ButtonVariant::Ghost,
                        reloading,
                        cx,
                    )
                    .tooltip(move |window, cx| tooltip_view(hint.clone(), window, cx))
                    .disabled(busy || reloading)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.reload_plugin(identity.clone(), window, cx);
                    })),
                )
            })
            .children(
                plugin
                    .contributions
                    .views
                    .iter()
                    .filter(|view| {
                        !load_failed
                            && plugin.enabled
                            && plugin.package_dir.is_some()
                            && view.location == "window"
                            && (view.nsh.is_some() || view.desktop.is_some())
                    })
                    .map(|view| {
                        let target = plugin.clone();
                        let view_id = view.id.clone();
                        ui::action_icon(
                            SharedString::from(format!("window:{}", view.id)),
                            FluxIcon::AppWindow,
                            view.title.clone(),
                            frame,
                            cx,
                        )
                        .disabled(busy)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(crate::ExtensionsEvent::OpenPluginView {
                                plugin: Box::new(target.clone()),
                                view: view_id.clone(),
                            });
                        }))
                    }),
            )
            .when(has_settings, |this| {
                let identity = identity.clone();
                this.child(
                    ui::action_icon(
                        "settings",
                        FluxIcon::Settings,
                        translator.text("pluginSettingsTooltip").to_owned(),
                        frame,
                        cx,
                    )
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_plugin(identity.clone(), PanelTab::Settings, window, cx);
                    })),
                )
            })
            .child({
                let identity = identity.clone();
                ui::action_icon(
                    "detail",
                    FluxIcon::Info,
                    translator.text("pluginViewDetail").to_owned(),
                    frame,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_plugin(identity.clone(), PanelTab::Overview, window, cx);
                }))
            })
            .child({
                let identity = identity.clone();
                let uninstalling = self.plugins.uninstalling.contains(&identity);
                let label =
                    SharedString::from(translator.text("pluginUninstallTooltip").to_owned());
                let hint = label.clone();
                loading_icon_button(
                    "uninstall",
                    label,
                    row_icon(FluxIcon::Trash2, frame),
                    ButtonVariant::Ghost,
                    uninstalling,
                    cx,
                )
                .tooltip(move |window, cx| tooltip_view(hint.clone(), window, cx))
                .disabled(busy)
                .on_click(cx.listener(move |this, _, window, cx| {
                    // 卸载需在面板里点两次确认。
                    this.open_panel(
                        PanelRequest {
                            target: PanelTarget::Installed(identity.clone()),
                            tab: PanelTab::Overview,
                            consent: None,
                            arm_uninstall: true,
                        },
                        window,
                        cx,
                    );
                }))
            })
            .child(
                div().pl(tokens.spacing.xs).child(
                    Switch::new("enabled")
                        .checked(plugin.enabled && !load_failed)
                        .disabled(busy || load_failed || consent_pending)
                        .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                            this.set_enabled(identity.clone(), *checked, window, cx);
                        })),
                ),
            )
    }

    /// 安装 / 重载失败提示：原因 + 复制 / 关闭。
    pub(crate) fn render_failure(
        &self,
        error: &str,
        identity: Option<String>,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let error = error.to_owned();
        let id = identity.as_deref().unwrap_or("install").to_owned();
        let buttons = h_flex().gap(frame.tokens.spacing.sm);
        #[cfg(test)]
        let buttons = {
            let selector = format!("plugin-failure-buttons-{id}");
            buttons.debug_selector(move || selector)
        };
        let copy = error.clone();
        v_flex()
            .w_full()
            .gap(frame.tokens.spacing.xs)
            .child(ui::notice(
                frame.tokens.colors.destructive,
                error,
                None,
                frame,
            ))
            .child(
                buttons
                    .child(
                        button(
                            SharedString::from(format!("copy-plugin-failure-{id}")),
                            frame.translator.text("pluginLoadErrorCopy").to_owned(),
                            ButtonVariant::Secondary,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()));
                        }),
                    )
                    .child(
                        button(
                            SharedString::from(format!("close-plugin-failure-{id}")),
                            frame.translator.text("close").to_owned(),
                            ButtonVariant::Ghost,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dismiss_failure(identity.as_deref(), cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    /// 「高级」区：操作记录入口、开发模式与手动安装。
    fn render_advanced(&self, frame: Frame<'_>, cx: &Context<Self>) -> Div {
        let Frame {
            translator,
            tokens,
            stale,
            ..
        } = frame;
        let row = || {
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(tokens.spacing.md)
                .px(tokens.spacing.md)
                .py(tokens.spacing.sm)
        };
        let label = |title: &str, desc: Option<&str>| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(tokens.spacing.xxs)
                .child(ui::title_text(translator.text(title).to_owned(), frame))
                .children(desc.map(|desc| ui::meta_text(translator.text(desc).to_owned(), frame)))
        };
        let activity = row()
            .id("plugin-activity")
            .relative()
            .cursor_pointer()
            .child(ui::row_layer(frame))
            .child(label("pluginActivityTitle", Some("pluginActivityDesc")))
            .child(
                Icon::new(FluxIcon::ChevronRight)
                    .with_size(gpui_component::Size::Size(frame.extended.icon.sm))
                    .text_color(frame.extended.colors.text_tertiary),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.show_page(ExtensionsPage::Activity, cx);
            }));
        let dev_switch = row()
            .child(label("pluginDevModeSwitch", Some("pluginDevModeDesc")))
            .child(
                Switch::new("plugin-dev-mode")
                    .checked(self.plugins.dev_mode)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.plugins.dev_mode = *checked;
                        cx.notify();
                    })),
            );

        let install = {
            let dev_dir = &self.plugins.dev_dir;
            let dev_dir_empty = dev_dir.is_empty();
            let zip = row()
                .pl_0()
                .relative()
                .child(label(
                    "pluginInstallFileTitle",
                    Some("pluginInstallFileDesc"),
                ))
                .child(
                    loading_button(
                        "plugin-install-zip",
                        translator.text("pluginChooseFile").to_owned(),
                        ButtonVariant::Secondary,
                        self.plugins.installing_file,
                        cx,
                    )
                    .disabled(stale || self.plugins.installing_file)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pick_plugin_zip(window, cx);
                    })),
                );
            let display = if dev_dir_empty {
                translator.text("pluginInstallDirPlaceholder").to_owned()
            } else {
                dev_dir.clone()
            };
            let folder_title = div()
                .w_full()
                .relative()
                .child(label("pluginInstallFolderTitle", None));
            let folder_input = div()
                .w_full()
                .pr(tokens.spacing.md)
                .child(input_with_action(
                    ui::path_box(display, dev_dir_empty, active_theme(cx)),
                    h_flex()
                        .gap(tokens.spacing.sm)
                        .items_center()
                        .child(
                            ui::action_icon(
                                "plugin-pick-dev-dir",
                                FluxIcon::FolderOpen,
                                translator.text("pluginInstallDirPlaceholder").to_owned(),
                                frame,
                                cx,
                            )
                            .disabled(self.plugins.installing_dir)
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.pick_dev_dir(window, cx);
                                },
                            )),
                        )
                        .child(
                            loading_button(
                                "plugin-install-dev-dir",
                                translator.text("pluginInstallDirButton").to_owned(),
                                ButtonVariant::Primary,
                                self.plugins.installing_dir,
                                cx,
                            )
                            .disabled(stale || dev_dir_empty || self.plugins.installing_dir)
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.install_dev_dir(window, cx);
                                },
                            )),
                        ),
                    cx,
                ));
            let indent = BranchStyle::indent(cx) + tokens.spacing.md;
            let spacing = tokens.spacing;
            Branch::new(
                "plugin-dev-install",
                self.plugins.dev_mode,
                2,
                BranchStyle::new(tokens.spacing.md, cx),
                move |tips, _, _| {
                    vec![
                        hover_row("plugin-dev-zip", 0, tips)
                            .pl(indent)
                            .child(zip.child(tips.tip(0)))
                            .into_any_element(),
                        hover_row("plugin-dev-folder", 1, tips)
                            .pl(indent)
                            .pt(spacing.sm)
                            .pb(spacing.md)
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap(spacing.xs)
                                    .child(folder_title.child(tips.tip(1)))
                                    .child(folder_input),
                            )
                            .into_any_element(),
                    ]
                },
            )
        };
        let dev_mode = v_flex().w_full().child(dev_switch).child(install);
        ui::list_card(
            vec![activity.into_any_element(), dev_mode.into_any_element()],
            frame,
            cx,
        )
    }
}

/// 分叉从属行：悬停时点亮通向它的连线。
fn hover_row(id: &'static str, index: usize, tips: &BranchTips) -> gpui::Stateful<Div> {
    let tips = tips.clone();
    div()
        .id(id)
        .w_full()
        .on_hover(move |hovered, _, cx| tips.set_hovered(index, *hovered, cx))
}

fn row_icon(icon: FluxIcon, frame: Frame<'_>) -> Icon {
    Icon::new(icon)
        .with_size(gpui_component::Size::Size(frame.extended.icon.md))
        .text_color(frame.tokens.colors.muted_foreground)
}

/// 卸载后收起中的行：只保留身份信息，不可交互。
fn departed_plugin_row(plugin: &PluginDto, frame: Frame<'_>, cx: &App) -> AnyElement {
    let size = active_theme(cx).text_extent(TILE_SIZE);
    let glyph = ui::plugin_glyph(
        &plugin.name,
        &plugin.description,
        &[],
        &plugin.permissions,
        plugin.dev_mode,
    );
    h_flex()
        .w_full()
        .items_start()
        .gap(frame.tokens.spacing.md)
        .px(frame.tokens.spacing.md)
        .py(frame.tokens.spacing.sm)
        .child(ui::tile(glyph, size, true, frame))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(frame.tokens.spacing.xxs)
                .child(ui::title_text(plugin.name.clone(), frame))
                .child(
                    ui::meta_text(plugin.description.clone(), frame)
                        .w_full()
                        .truncate(),
                ),
        )
        .into_any_element()
}
