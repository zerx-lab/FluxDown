//! 插件市场子页：搜索 / 排序 / 收藏工具栏 + 双列卡片（窄宽度单列）。
//! 专属插件区复用同一套安装按钮与条目行。

use std::collections::HashMap;

use fluxdown_protocol::{MarketEntryDto, PluginDto};
use fluxdown_ui_components::{
    Button, ButtonVariant, FluxIcon, StateLayer, button, loading_button, truncated_text,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, Context, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, relative,
};
use gpui_component::{h_flex, v_flex};

use super::{Frame, plugins::MARKET_PAGE_SIZE, private_plugins::expiry_date};
use crate::{
    ExtensionsView,
    components::{
        panel::{PanelRequest, PanelTab, PanelTarget},
        plugin_detail::yanked_label,
    },
    market::{
        MarketAction, arrange_market, filter_market, is_private_entry, market_action, page_of,
        risk_of,
    },
    ui,
};

/// 市场卡片的最小宽度：容器放不下两张时降为单列。
const CARD_MIN_WIDTH: f32 = 260.;
/// 「安装 / 更新 / 已安装」按钮的最小宽度：不同文案保持同宽对齐。
const ACTION_MIN_WIDTH: f32 = 76.;
/// 卡片简介的最多行数。
const DESCRIPTION_LINES: usize = 3;

/// 市场安装按钮（未绑定点击）：按状态取文案与外观。
pub(crate) fn market_action_button(
    id: impl Into<ElementId>,
    entry: &MarketEntryDto,
    action: MarketAction,
    pending: bool,
    frame: Frame<'_>,
    cx: &App,
) -> Button {
    let key = match (action, pending) {
        (MarketAction::Install, false) => "marketInstallButton",
        (MarketAction::Install, true) => "marketInstallingButton",
        (MarketAction::Update, false) => "marketUpdateButton",
        (MarketAction::Update, true) => "marketUpdatingButton",
        (MarketAction::Installed, _) => "marketInstalledButton",
        (MarketAction::Unavailable, _) => "marketUnavailableButton",
        (MarketAction::NeedsAppUpdate, _) => "marketNeedsAppUpdate",
    };
    let label = frame
        .translator
        .text_with(key, &[("version", &entry.min_app_version)]);
    let actionable = matches!(action, MarketAction::Install | MarketAction::Update);
    let variant = if action == MarketAction::Install {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    };
    loading_button(id, label, variant, pending, cx)
        .flex_none()
        .min_w(active_theme(cx).text_extent(ACTION_MIN_WIDTH))
        .disabled(!actionable || pending || frame.stale)
}

/// 条目展示名：索引缺名时回退插件 id。
fn entry_name(entry: &MarketEntryDto) -> &str {
    if entry.name.is_empty() {
        &entry.plugin_id
    } else {
        &entry.name
    }
}

impl ExtensionsView {
    pub(crate) fn render_market_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.ensure_market_loaded(window, cx);
        self.ensure_favorites_loaded(window, cx);
        let search = self.ensure_market_search(window, cx);
        let query = search.read(cx).value().to_string();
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
        let market = &self.plugins.market;
        let mut root = v_flex()
            .w_full()
            .gap(tokens.spacing.md)
            .child(self.render_market_toolbar(&search, frame, cx))
            .children(self.favorites_load_failed_hint(frame))
            .children(
                self.install_error()
                    .map(|error| self.render_failure(error, None, frame, cx)),
            );
        if market.loading && market.entries.is_empty() {
            return root.child(ui::meta_text(
                translator.text("pluginCommonLoading").to_owned(),
                frame,
            ));
        }
        if let Some(error) = &market.error {
            return root.child(ui::status_line(
                FluxIcon::CircleAlert,
                tokens.colors.destructive,
                translator.text_with("marketLoadFailed", &[("message", error)]),
                frame,
            ));
        }
        if market.catalog.is_empty() {
            return root.child(ui::empty_state(
                FluxIcon::Package,
                translator.text("marketEmpty").to_owned(),
                None,
                frame,
            ));
        }
        let favorites = &market.favorites;
        let favorites_only = market.favorites_only && favorites.signed_in && !favorites.load_failed;
        let filtered = arrange_market(
            filter_market(&market.catalog, &query),
            market.sort,
            &favorites.counts,
            &favorites.mine,
            favorites_only,
        );
        if filtered.is_empty() {
            let (icon, key) = if favorites_only {
                (FluxIcon::Star, "marketFavoritesEmpty")
            } else {
                (FluxIcon::Search, "marketSearchNoResult")
            };
            return root.child(ui::empty_state(
                icon,
                translator.text(key).to_owned(),
                None,
                frame,
            ));
        }
        let installed_by_id = self
            .controller
            .plugins()
            .iter()
            .map(|plugin| (plugin.identity.as_str(), plugin))
            .collect::<HashMap<_, _>>();
        let (visible, remaining) = page_of(&filtered, market.limit);
        let cards = visible
            .iter()
            .map(|entry| self.render_market_card(entry, &installed_by_id, frame, cx))
            .collect::<Vec<_>>();
        // 奇数张时补一个零高占位，末行卡片不会独占整行。
        let filler = (cards.len() % 2 == 1).then(|| {
            div()
                .flex_grow(1.)
                .flex_basis(relative(0.45))
                .min_w(active_theme(cx).text_extent(CARD_MIN_WIDTH))
        });
        root = root.child(
            div()
                .flex()
                .flex_wrap()
                .w_full()
                .gap(tokens.spacing.md)
                .children(cards)
                .children(filler),
        );
        root.when(remaining > 0, |this| {
            this.child(
                h_flex().justify_center().child(
                    button(
                        "market-show-more",
                        translator
                            .text_with("marketShowMore", &[("count", &remaining.to_string())]),
                        ButtonVariant::Secondary,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.plugins.market.limit += MARKET_PAGE_SIZE;
                        cx.notify();
                    })),
                ),
            )
        })
    }

    fn render_market_card(
        &self,
        entry: &MarketEntryDto,
        installed_by_id: &HashMap<&str, &PluginDto>,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Frame {
            translator, tokens, ..
        } = frame;
        let theme = active_theme(cx);
        let installed = installed_by_id.get(entry.plugin_id.as_str()).copied();
        let action = market_action(entry, installed, self.controller.host_version());
        let pending = self.plugins.market.pending.contains(&entry.plugin_id);
        let display = entry.localized(translator.locale());
        let name = entry_name(&display);
        let byline = if entry.author.is_empty() {
            format!("v{}", entry.version)
        } else {
            format!("v{} · {}", entry.version, entry.author)
        };
        let target = entry.clone();
        v_flex()
            .id(SharedString::from(format!(
                "market-card-{}",
                entry.plugin_id
            )))
            .relative()
            .flex_grow(1.)
            .flex_basis(relative(0.45))
            .min_w(theme.text_extent(CARD_MIN_WIDTH))
            .p(tokens.spacing.md)
            .gap(tokens.spacing.sm)
            .rounded(tokens.radius.lg)
            .border(frame.extended.stroke.thin)
            .border_color(frame.extended.colors.hairline)
            .bg(theme.raised(tokens.colors.surface))
            .child(StateLayer::new(tokens.radius.lg).hover(frame.extended.colors.row_hover))
            .child(
                h_flex()
                    .w_full()
                    .gap(tokens.spacing.sm)
                    .items_center()
                    .child(ui::tile(
                        ui::plugin_glyph(
                            name,
                            &display.description,
                            &entry.tags,
                            &entry.permissions,
                            false,
                        ),
                        theme.density().control + tokens.spacing.sm,
                        false,
                        frame,
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                self.name_link(entry, frame, cx).child(
                                    ui::title_box(frame)
                                        .truncate()
                                        .child(truncated_text("title", name.to_owned())),
                                ),
                            )
                            .child(ui::meta_text(byline, frame).truncate()),
                    )
                    .child(self.detail_icon(entry, frame, cx)),
            )
            // 长简介收成三行，全文在详情面板。
            .child(
                div().w_full().flex_1().child(
                    ui::meta_text(display.description.clone(), frame)
                        .text_ellipsis()
                        .line_clamp(DESCRIPTION_LINES),
                ),
            )
            .children(ui::homepage_link("homepage", &entry.homepage, frame))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(tokens.spacing.xs)
                    .child(ui::risk_chip("risk", risk_of(&entry.permissions), frame))
                    .children(
                        yanked_label(translator, &entry.yanked)
                            .map(|label| ui::tone_pill(label, tokens.colors.destructive, frame)),
                    )
                    .child(div().flex_1())
                    .child(self.render_favorite_button(&entry.plugin_id, frame, cx))
                    .child(
                        market_action_button("install", entry, action, pending, frame, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.request_market_install(target.clone(), window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    /// 可点击的名称容器：点击打开条目详情面板。
    fn name_link(
        &self,
        entry: &MarketEntryDto,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let target = entry.clone();
        div()
            .id("name")
            .min_w_0()
            .cursor_pointer()
            .hover(|style| style.text_color(frame.extended.colors.accent_text))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_market_entry(target.clone(), window, cx);
            }))
    }

    fn open_market_entry(
        &mut self,
        entry: MarketEntryDto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_panel(
            PanelRequest {
                target: PanelTarget::Market(Box::new(entry)),
                tab: PanelTab::Overview,
                consent: None,
                arm_uninstall: false,
            },
            window,
            cx,
        );
    }

    /// 打开条目详情面板的图标按钮。
    fn detail_icon(&self, entry: &MarketEntryDto, frame: Frame<'_>, cx: &Context<Self>) -> Button {
        let target = entry.clone();
        ui::action_icon(
            "detail",
            FluxIcon::Info,
            frame.translator.text("pluginViewDetail").to_owned(),
            frame,
            cx,
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_market_entry(target.clone(), window, cx);
        }))
    }

    /// 专属插件区的目录行：「专属」标签与授权到期，没有收藏星标（收藏只属于公开市场）。
    pub(crate) fn render_catalog_row(
        &self,
        entry: &MarketEntryDto,
        action: MarketAction,
        pending: bool,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Frame {
            translator, tokens, ..
        } = frame;
        let display = entry.localized(translator.locale());
        let name = entry_name(&display);
        let private = is_private_entry(entry);
        let expiry = private
            .then(|| expiry_date(entry.expires_at.as_deref()))
            .flatten()
            .map(|date| translator.text_with("privatePluginExpires", &[("date", &date)]));
        let target = entry.clone();
        h_flex()
            .id(SharedString::from(format!(
                "catalog-row-{}",
                entry.plugin_id
            )))
            .relative()
            .w_full()
            .items_start()
            .gap(tokens.spacing.md)
            .p(tokens.spacing.md)
            .child(ui::row_layer(frame))
            .child(ui::tile(
                ui::plugin_glyph(
                    name,
                    &display.description,
                    &entry.tags,
                    &entry.permissions,
                    false,
                ),
                active_theme(cx).density().control + tokens.spacing.sm,
                false,
                frame,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(tokens.spacing.xxs)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(tokens.spacing.sm)
                            .child(
                                self.name_link(entry, frame, cx)
                                    .child(ui::title_text(name.to_owned(), frame)),
                            )
                            .child(ui::meta_text(format!("v{}", entry.version), frame))
                            .when(private, |this| {
                                this.child(ui::tone_pill(
                                    translator.text("privatePluginBadge").to_owned(),
                                    tokens.colors.primary,
                                    frame,
                                ))
                            })
                            .children(yanked_label(translator, &entry.yanked).map(|label| {
                                ui::tone_pill(label, tokens.colors.destructive, frame)
                            })),
                    )
                    .child(ui::meta_text(display.description.clone(), frame))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(tokens.spacing.sm)
                            .pt(tokens.spacing.xxs)
                            .child(ui::risk_chip("risk", risk_of(&entry.permissions), frame))
                            .when(!entry.author.is_empty(), |this| {
                                this.child(ui::meta_text(entry.author.clone(), frame))
                            })
                            .children(expiry.map(|expiry| ui::meta_text(expiry, frame)))
                            .children(ui::homepage_link("homepage", &entry.homepage, frame)),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(tokens.spacing.xs)
                    .child(self.detail_icon(entry, frame, cx))
                    .child(
                        market_action_button("install", entry, action, pending, frame, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.request_market_install(target.clone(), window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}
