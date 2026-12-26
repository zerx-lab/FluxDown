//! 插件页「多个插件可处理同一链接」：把 `PluginDto.resolverUrlConflicts` 按站点分组，
//! 首页提示卡直接为站点选定默认插件（`daemon.plugin.setSiteDefault` 携带候选，尚无记录也能写）。
//! 用户确认过、且覆盖全部冲突插件的站点移出提示卡，改由「默认插件」子页管理——卡片只列
//! 还需要处理的事项。两侧主机都是通配（或 `magnet:` 等无主机链接）的重叠无法按站点
//! 解决，只说明后果；同插件重复声明属于插件作者的问题，只在开发模式显示；待授权插件
//! 尚未参与匹配，不进卡片，只在安装 / 启用后的提示里预告。

use fluxdown_protocol::{PluginDto, PluginSiteDefaultDto};
use fluxdown_ui_components::{
    ButtonVariant, FluxIcon, card, choice_chip, loading_button, tooltip_view,
};
use fluxdown_ui_i18n::Translator;
use gpui::{
    App, Context, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, div, prelude::FluentBuilder as _,
};
use gpui_component::{Icon, Sizable as _, h_flex, v_flex};

use super::{Frame, site_defaults::plugin_display_name};
use crate::{ExtensionsView, ui};

/// 两个已启用插件在同一站点上的重叠（按站点合并）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SiteConflict<'a> {
    /// 站点键（同 `PluginSiteDefaultDto.site`）。
    pub site: &'a str,
    /// 能处理该站点链接的插件，按插件列表顺序。
    pub plugins: Vec<&'a str>,
    /// 参与重叠的（插件，模式），去重。
    pub patterns: Vec<(&'a str, &'a str)>,
}

/// 一对插件的单条重叠示例。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PairConflict<'a> {
    pub owner: &'a str,
    pub pattern: &'a str,
    pub other: &'a str,
    pub other_pattern: &'a str,
    pub site: Option<&'a str>,
}

/// 按处理方式分好类的冲突。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ConflictReport<'a> {
    /// 双方都已启用、可用站点默认插件解决。
    pub sites: Vec<SiteConflict<'a>>,
    /// 双方都已启用、但无法确定站点（下载时只能询问）。
    pub unscoped: Vec<PairConflict<'a>>,
    /// 一方待授权：目前不会同时参与匹配。
    pub pending: Vec<PairConflict<'a>>,
    /// 同一插件内重复声明的模式。
    pub duplicates: Vec<PairConflict<'a>>,
}

/// 站点冲突当前的处理状态（对照站点默认记录）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SiteResolution<'a> {
    /// 用户确认过、覆盖全部冲突插件的默认插件：下载不再询问。
    Confirmed,
    /// 无人值守下载自动选用、尚未确认的插件。
    Automatic(&'a str),
    /// 没有可用记录：下载时询问。
    Unset,
}

/// 分类冲突；`identity` 为 `Some` 时只取与该插件相关的配对（操作后提示）。
pub(crate) fn conflict_report<'a>(
    plugins: &'a [PluginDto],
    identity: Option<&str>,
) -> ConflictReport<'a> {
    let enabled = |id: &str| plugins.iter().any(|p| p.enabled && p.identity == id);
    let order = |id: &str| plugins.iter().position(|p| p.identity == id);
    let mut report = ConflictReport::default();
    for owner in plugins {
        for conflict in &owner.resolver_url_conflicts {
            if identity.is_some_and(|id| id != owner.identity && id != conflict.other_identity) {
                continue;
            }
            let pair = PairConflict {
                owner: &owner.identity,
                pattern: &conflict.pattern,
                other: &conflict.other_identity,
                other_pattern: &conflict.other_pattern,
                site: conflict.site.as_deref(),
            };
            if pair.owner == pair.other {
                report.duplicates.push(pair);
            } else if !owner.enabled || !enabled(pair.other) {
                report.pending.push(pair);
            } else if let Some(site) = pair.site {
                let index = match report.sites.iter().position(|s| s.site == site) {
                    Some(index) => index,
                    None => {
                        report.sites.push(SiteConflict {
                            site,
                            plugins: Vec::new(),
                            patterns: Vec::new(),
                        });
                        report.sites.len() - 1
                    }
                };
                let Some(group) = report.sites.get_mut(index) else {
                    continue;
                };
                for (plugin, pattern) in
                    [(pair.owner, pair.pattern), (pair.other, pair.other_pattern)]
                {
                    if !group.plugins.contains(&plugin) {
                        group.plugins.push(plugin);
                    }
                    if !group.patterns.contains(&(plugin, pattern)) {
                        group.patterns.push((plugin, pattern));
                    }
                }
            } else {
                report.unscoped.push(pair);
            }
        }
    }
    for group in &mut report.sites {
        group.plugins.sort_by_key(|id| order(id));
        group.patterns.sort_by_key(|(id, _)| order(id));
    }
    report.sites.sort_by(|a, b| a.site.cmp(b.site));
    report
}

/// 对照站点默认记录判断该站点是否已处理。记录须选中冲突插件之一；已确认的记录还须
/// 覆盖全部冲突插件，否则引擎遇到集合外插件仍会询问，按未处理显示。
pub(crate) fn site_resolution<'a>(
    conflict: &SiteConflict<'_>,
    defaults: &'a [PluginSiteDefaultDto],
) -> SiteResolution<'a> {
    let Some(entry) = defaults.iter().find(|d| d.site == conflict.site) else {
        return SiteResolution::Unset;
    };
    if !conflict.plugins.contains(&entry.identity.as_str()) {
        return SiteResolution::Unset;
    }
    if entry.automatic {
        return SiteResolution::Automatic(&entry.identity);
    }
    if conflict
        .plugins
        .iter()
        .all(|plugin| entry.candidates.iter().any(|c| c == plugin))
    {
        SiteResolution::Confirmed
    } else {
        SiteResolution::Unset
    }
}

fn join_names(plugins: &[PluginDto], ids: &[&str], translator: &Translator) -> String {
    ids.iter()
        .map(|id| plugin_display_name(plugins, id))
        .collect::<Vec<_>>()
        .join(translator.text("pluginResolverConflictJoin"))
}

fn push_unique<'a>(list: &mut Vec<&'a str>, items: impl IntoIterator<Item = &'a str>) {
    for item in items {
        if !list.contains(&item) {
            list.push(item);
        }
    }
}

/// 安装 / 启用成功后的提示：用一两句话说明影响与去处，不罗列模式。
/// 已确认站点默认插件的站点不再提示；没有需要处理的事项时返回 `None`。
pub(crate) fn conflict_notice(
    plugins: &[PluginDto],
    defaults: &[PluginSiteDefaultDto],
    identity: &str,
    translator: &Translator,
) -> Option<String> {
    let report = conflict_report(plugins, Some(identity));
    let mut lines = Vec::new();

    let open: Vec<&SiteConflict<'_>> = report
        .sites
        .iter()
        .filter(|site| site_resolution(site, defaults) != SiteResolution::Confirmed)
        .collect();
    if !open.is_empty() {
        let mut ids = Vec::new();
        for site in &open {
            push_unique(&mut ids, site.plugins.iter().copied());
        }
        let sites = open
            .iter()
            .map(|site| site.site)
            .collect::<Vec<_>>()
            .join(translator.text("pluginResolverConflictJoin"));
        lines.push(translator.text_with(
            "pluginResolverConflictNoticeSites",
            &[
                ("plugins", &join_names(plugins, &ids, translator)),
                ("sites", &sites),
            ],
        ));
    }
    if !report.unscoped.is_empty() {
        let mut ids = Vec::new();
        for pair in &report.unscoped {
            push_unique(&mut ids, [pair.owner, pair.other]);
        }
        lines.push(translator.text_with(
            "pluginResolverConflictNoticeAny",
            &[("plugins", &join_names(plugins, &ids, translator))],
        ));
    }
    if !report.pending.is_empty() {
        let mut ids = Vec::new();
        for pair in &report.pending {
            push_unique(&mut ids, [pair.owner, pair.other]);
        }
        lines.push(translator.text_with(
            "pluginResolverConflictNoticePending",
            &[("plugins", &join_names(plugins, &ids, translator))],
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// 首页「多个插件可用」提示卡的数据（自有快照：卡片移除时用它播收起动画）。
#[derive(Clone)]
pub(crate) struct AskCard {
    pub site: String,
    /// （identity，展示名，图标）。
    options: Vec<(String, SharedString, FluxIcon)>,
    /// 无人值守下载自动选用、尚未确认的插件。
    automatic: Option<String>,
    patterns: SharedString,
}

/// 参与重叠的匹配规则（插件名：模式）。
fn patterns_text(
    plugins: &[PluginDto],
    patterns: &[(&str, &str)],
    translator: &Translator,
) -> SharedString {
    let mut text = translator.text("pluginResolverConflictPatterns").to_owned();
    for (plugin, pattern) in patterns {
        text.push('\n');
        text.push_str(plugin_display_name(plugins, plugin));
        text.push_str(": ");
        text.push_str(pattern);
    }
    SharedString::from(text)
}

/// 悬停显示匹配规则，行内只放图标，不让技术细节占版面。
fn patterns_hint(
    id: impl Into<ElementId>,
    text: SharedString,
    frame: Frame<'_>,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_none()
        .child(
            Icon::new(FluxIcon::Info)
                .size(frame.extended.icon.md)
                .text_color(frame.tokens.colors.muted_foreground),
        )
        .tooltip(move |window, cx| tooltip_view(text.clone(), window, cx))
}

impl ExtensionsView {
    /// 尚需用户决定的站点冲突。
    pub(crate) fn ask_cards(&self, cx: &App) -> Vec<AskCard> {
        let defaults = &self.plugins.site_defaults;
        // 首次读取站点默认在途：先不渲染，避免已处理的站点闪现。
        if !defaults.loaded && defaults.loading {
            return Vec::new();
        }
        let translator = self.translator.read(cx);
        let plugins = self.controller.plugins();
        conflict_report(plugins, None)
            .sites
            .iter()
            .filter_map(|site| {
                let automatic = match site_resolution(site, &defaults.entries) {
                    SiteResolution::Confirmed => return None,
                    SiteResolution::Automatic(identity) => Some(identity.to_owned()),
                    SiteResolution::Unset => None,
                };
                let options = site
                    .plugins
                    .iter()
                    .map(|identity| {
                        let plugin = plugins.iter().find(|plugin| plugin.identity == *identity);
                        let glyph = plugin.map_or(FluxIcon::Package, |plugin| {
                            ui::plugin_glyph(
                                &plugin.name,
                                &plugin.description,
                                &[],
                                &plugin.permissions,
                                plugin.dev_mode,
                            )
                        });
                        let name = plugin_display_name(plugins, identity).to_owned();
                        ((*identity).to_owned(), SharedString::from(name), glyph)
                    })
                    .collect();
                Some(AskCard {
                    site: site.site.to_owned(),
                    options,
                    automatic,
                    patterns: patterns_text(plugins, &site.patterns, translator),
                })
            })
            .collect()
    }

    /// 一张「这个网站默认用哪个插件」卡片：点插件即设为默认；自动选用项另给「确认」。
    pub(crate) fn render_ask_card(
        &self,
        ask: &AskCard,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let translator = frame.translator;
        let tokens = frame.tokens;
        let site_busy = self.plugins.site_defaults.busy.contains(&ask.site);
        let busy = frame.stale || site_busy;
        let candidates = ask
            .options
            .iter()
            .map(|(identity, _, _)| identity.clone())
            .collect::<Vec<_>>();
        let pick = |identity: String| {
            let site = ask.site.clone();
            let candidates = candidates.clone();
            cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                this.set_site_default(
                    site.clone(),
                    Some(identity.clone()),
                    candidates.clone(),
                    window,
                    cx,
                );
            })
        };
        let options = ask.options.iter().map(|(identity, name, glyph)| {
            let selected = ask.automatic.as_deref() == Some(identity.as_str());
            choice_chip(
                SharedString::from(identity.clone()),
                name.clone(),
                selected,
                cx,
            )
            // 图标排在名称前：按钮自带的标签子节点在前，反向排布。
            .flex_row_reverse()
            .gap(tokens.spacing.xs)
            .child(
                Icon::new(*glyph)
                    .with_size(gpui_component::Size::Size(frame.extended.icon.md))
                    .text_color(tokens.colors.muted_foreground),
            )
            .disabled(busy)
            .on_click(pick(identity.clone()))
        });
        let count = ask.options.len().to_string();
        card(cx)
            .id(SharedString::from(format!("ask-{}", ask.site)))
            .w_full()
            .flex()
            .flex_col()
            .gap(tokens.spacing.sm)
            .p(tokens.spacing.md)
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(tokens.spacing.sm)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(tokens.spacing.xxs)
                            .child(ui::title_text(
                                translator.text_with(
                                    "pluginAskDefault",
                                    &[("site", &ask.site), ("count", &count)],
                                ),
                                frame,
                            ))
                            .child(ui::meta_text(
                                translator.text("pluginAskHint").to_owned(),
                                frame,
                            )),
                    )
                    .when(ask.automatic.is_some(), |this| {
                        this.child(ui::tone_pill(
                            translator.text("pluginSiteDefaultAutomatic").to_owned(),
                            frame.extended.colors.warning,
                            frame,
                        ))
                    })
                    .child(patterns_hint("patterns", ask.patterns.clone(), frame)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(tokens.spacing.sm)
                    .children(options)
                    .when_some(ask.automatic.clone(), |this, identity| {
                        this.child(
                            loading_button(
                                "confirm",
                                translator.text("pluginSiteDefaultConfirm").to_owned(),
                                ButtonVariant::Primary,
                                site_busy,
                                cx,
                            )
                            .disabled(busy)
                            .on_click(pick(identity)),
                        )
                    }),
            )
            .into_any_element()
    }

    /// 无法按站点设默认的重叠，以及开发模式下的重复规则；没有时不渲染。
    pub(crate) fn render_conflict_notes(
        &self,
        frame: Frame<'_>,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let plugins = self.controller.plugins();
        let report = conflict_report(plugins, None);
        let duplicates = if self.plugins.dev_mode {
            report.duplicates.as_slice()
        } else {
            &[]
        };
        if report.unscoped.is_empty() && duplicates.is_empty() {
            return None;
        }
        let translator = frame.translator;
        let tokens = frame.tokens;
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        for (index, pair) in report.unscoped.iter().enumerate() {
            let first = plugin_display_name(plugins, pair.owner);
            let second = plugin_display_name(plugins, pair.other);
            rows.push(
                h_flex()
                    .w_full()
                    .gap(tokens.spacing.sm)
                    .items_center()
                    .p(tokens.spacing.md)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(tokens.spacing.xxs)
                            .child(ui::title_text(
                                translator.text_with(
                                    "pluginResolverConflictPair",
                                    &[("first", first), ("second", second)],
                                ),
                                frame,
                            ))
                            .child(ui::meta_text(
                                translator.text("pluginResolverConflictAnyHint").to_owned(),
                                frame,
                            )),
                    )
                    .child(patterns_hint(
                        ("resolver-conflict-any-patterns", index),
                        patterns_text(
                            plugins,
                            &[(pair.owner, pair.pattern), (pair.other, pair.other_pattern)],
                            translator,
                        ),
                        frame,
                    ))
                    .into_any_element(),
            );
        }
        if !duplicates.is_empty() {
            let mut block = v_flex()
                .w_full()
                .gap(tokens.spacing.xxs)
                .p(tokens.spacing.md)
                .child(ui::title_text(
                    translator
                        .text("pluginResolverConflictDuplicates")
                        .to_owned(),
                    frame,
                ));
            for pair in duplicates {
                block = block.child(ui::meta_text(
                    format!(
                        "{}: {} = {}",
                        plugin_display_name(plugins, pair.owner),
                        pair.pattern,
                        pair.other_pattern
                    ),
                    frame,
                ));
            }
            rows.push(block.into_any_element());
        }
        Some(ui::list_card(rows, frame, cx))
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{PluginDto, PluginSiteDefaultDto};
    use fluxdown_ui_i18n::I18nCatalog;
    use serde_json::json;

    use super::{SiteResolution, conflict_notice, conflict_report, site_resolution};

    fn plugins() -> Vec<PluginDto> {
        serde_json::from_value(json!([
            {
                "identity": "yt@test", "name": "YouTube", "version": "1", "enabled": true,
                "disabledReason": "None", "devMode": false, "settings": [], "settingsValues": {},
                "resolverUrlConflicts": [
                    {"pattern": "*://www.youtube.com/watch*", "otherIdentity": "any@test",
                     "otherPattern": "*://*/*", "site": "youtube.com"},
                    {"pattern": "*://www.youtube.com/watch*", "otherIdentity": "yt@test",
                     "otherPattern": "*://WWW.youtube.com/watch*"},
                    {"pattern": "*://www.youtube.com/watch*", "otherIdentity": "new@test",
                     "otherPattern": "*://*.youtube.com/*", "site": "youtube.com"}
                ]
            },
            {
                "identity": "any@test", "name": "Any", "version": "1", "enabled": true,
                "disabledReason": "None", "devMode": false, "settings": [], "settingsValues": {},
                "resolverUrlConflicts": [
                    {"pattern": "*://*/*", "otherIdentity": "all@test", "otherPattern": "*"},
                    {"pattern": "*://*/*", "otherIdentity": "bili@test",
                     "otherPattern": "*://www.bilibili.com/*", "site": "bilibili.com"}
                ]
            },
            {
                "identity": "all@test", "name": "All", "version": "1", "enabled": true,
                "disabledReason": "None", "devMode": false, "settings": [], "settingsValues": {}
            },
            {
                "identity": "bili@test", "name": "Bili", "version": "1", "enabled": true,
                "disabledReason": "None", "devMode": false, "settings": [], "settingsValues": {}
            },
            {
                "identity": "new@test", "name": "New", "version": "1", "enabled": false,
                "disabledReason": "ConsentRequired", "devMode": false, "settings": [],
                "settingsValues": {}
            }
        ]))
        .unwrap()
    }

    fn record(
        site: &str,
        identity: &str,
        candidates: &[&str],
        automatic: bool,
    ) -> PluginSiteDefaultDto {
        PluginSiteDefaultDto {
            site: site.into(),
            identity: identity.into(),
            candidates: candidates.iter().map(|c| (*c).to_owned()).collect(),
            automatic,
        }
    }

    #[test]
    fn groups_active_pairs_by_site_and_separates_the_rest() {
        let plugins = plugins();
        let report = conflict_report(&plugins, None);
        let sites: Vec<_> = report
            .sites
            .iter()
            .map(|s| (s.site, s.plugins.clone()))
            .collect();
        assert_eq!(
            sites,
            [
                ("bilibili.com", vec!["any@test", "bili@test"]),
                ("youtube.com", vec!["yt@test", "any@test"]),
            ]
        );
        assert_eq!(report.unscoped.len(), 1);
        assert_eq!(report.unscoped[0].other, "all@test");
        assert_eq!(report.pending.len(), 1);
        assert_eq!(report.pending[0].other, "new@test");
        assert_eq!(report.duplicates.len(), 1);

        let only_bili = conflict_report(&plugins, Some("bili@test"));
        assert_eq!(only_bili.sites.len(), 1);
        assert!(only_bili.unscoped.is_empty() && only_bili.pending.is_empty());
    }

    #[test]
    fn site_is_resolved_only_by_a_confirmed_record_covering_every_plugin() {
        let plugins = plugins();
        let report = conflict_report(&plugins, None);
        let youtube = &report.sites[1];
        assert_eq!(site_resolution(youtube, &[]), SiteResolution::Unset);
        let confirmed = [record(
            "youtube.com",
            "yt@test",
            &["any@test", "yt@test"],
            false,
        )];
        assert_eq!(
            site_resolution(youtube, &confirmed),
            SiteResolution::Confirmed
        );
        let partial = [record(
            "youtube.com",
            "yt@test",
            &["yt@test", "x@test"],
            false,
        )];
        assert_eq!(site_resolution(youtube, &partial), SiteResolution::Unset);
        let automatic = [record(
            "youtube.com",
            "any@test",
            &["any@test", "yt@test"],
            true,
        )];
        assert_eq!(
            site_resolution(youtube, &automatic),
            SiteResolution::Automatic("any@test")
        );
        let other = [record(
            "youtube.com",
            "gone@test",
            &["gone@test", "yt@test"],
            false,
        )];
        assert_eq!(site_resolution(youtube, &other), SiteResolution::Unset);
    }

    #[test]
    fn notice_names_plugins_and_sites_and_skips_confirmed_sites() {
        let plugins = plugins();
        let translator = I18nCatalog::load_embedded().unwrap().translator("en");
        let notice = conflict_notice(&plugins, &[], "any@test", &translator).unwrap();
        let sites = translator.text_with(
            "pluginResolverConflictNoticeSites",
            &[
                ("plugins", "Any, Bili, YouTube"),
                ("sites", "bilibili.com, youtube.com"),
            ],
        );
        let any = translator.text_with(
            "pluginResolverConflictNoticeAny",
            &[("plugins", "Any, All")],
        );
        assert_eq!(notice, format!("{sites}\n{any}"));

        let confirmed = [record(
            "bilibili.com",
            "bili@test",
            &["any@test", "bili@test"],
            false,
        )];
        assert!(conflict_notice(&plugins, &confirmed, "bili@test", &translator).is_none());

        let pending = conflict_notice(&plugins, &[], "new@test", &translator).unwrap();
        assert_eq!(
            pending,
            translator.text_with(
                "pluginResolverConflictNoticePending",
                &[("plugins", "YouTube, New")]
            )
        );
    }
}
