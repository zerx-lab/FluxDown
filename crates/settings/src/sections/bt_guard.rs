//! BT 防吸血：主页面的三个入口，以及子页「检测与限制」（总开关与今日统计 / 检测规则 / 客户端规则 /
//! 限制方式 / 检测范围）、「封禁名单」（名单 / 名单来源 / 证据上报）和「检测记录」。
//! 列表面板见 `bt_guard_bans` / `bt_guard_events`。
//!
//! 总览（`daemon.bt.guard.state`）存放在 [`SettingsStore`]：行在渲染期按需加载，`BtGuardChanged`
//! 事件后重新放行。所有键名、范围与枚举以 `fluxdown_protocol` 目录为准。

use fluxdown_protocol::{BtGuardCloudStatusDto, BtGuardFilterSourceDto};
use fluxdown_ui_components::{
    ButtonVariant, DialogIntent, Reveal, color_transition, dialog_title, level_transition,
};
use fluxdown_ui_theme::active_theme;
use gpui::{
    AnyElement, App, Div, Empty, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{Disableable as _, WindowExt as _, h_flex, switch::Switch, v_flex};

use super::bt::options;
use super::{
    SectionContext, bt_guard_add_dialog, bt_guard_bans, bt_guard_client_rules, bt_guard_events,
    subscription::{self, ListFormat, format_unix},
};
use crate::model::bt_guard::{attribution_url, format_bytes};
use crate::store::{BT_GUARD_STATE_LOAD, SettingsStore};
use crate::ui::{
    Control, SettingsRow, SettingsSection, SettingsTab, body_text, meta_text, row_button,
    row_loading_button, tone_chip,
};

const REPORT_KEY: &str = "bt_guard_report_enabled";

const GUARD_TAB: &str = "guard";
const BANS_TAB: &str = "bans";
const EVENTS_TAB: &str = "events";

/// BT 主页面「防吸血」分组：三个子页入口。
pub(crate) fn entry_section(ctx: &SectionContext, store: &SettingsStore) -> SettingsSection {
    let state = store.bt_guard_state();
    let bans = state.map_or_else(SharedString::default, |state| {
        let counts = &state.counts;
        let total = [counts.manual, counts.auto, counts.cloud, counts.file]
            .into_iter()
            .map(|n| n as usize)
            .sum();
        ctx.t_count("setValueItems", total)
    });
    let events = state.map_or_else(SharedString::default, |state| {
        let today = state.stats.today_observed + state.stats.today_enforced;
        ctx.t_with("setValueTodayItems", &[("n", &today.to_string())])
    });
    let load = ctx.store();
    ctx.section("Guard").rows([
        ctx.subpage(
            "bt",
            GUARD_TAB,
            "BtGuard",
            ctx.on_off(store.daemon_bool("bt_guard_enabled")),
        ),
        // 入口行可见时才加载总览，封禁数与今日记录数来自它。
        ctx.subpage("bt", BANS_TAB, "BtBans", bans)
            .footer(move |_, _, _, cx: &mut App| {
                ensure_state(&load, cx);
                Empty
            }),
        ctx.subpage("bt", EVENTS_TAB, "BtEvents", events),
    ])
}

/// 防吸血的三个子页：检测与限制、封禁名单、检测记录。
pub(crate) fn tabs(ctx: &SectionContext, store: &SettingsStore) -> [SettingsTab; 3] {
    let enabled = store.daemon_bool("bt_guard_enabled");
    let add_store = ctx.store();
    let translator = ctx.translator.clone();
    let add_label = ctx.t("btGuardAddEntry");
    [
        ctx.subtab(GUARD_TAB, "BtGuard")
            .sections([
                general_section(ctx),
                rules_section(ctx, store),
                bt_guard_client_rules::section(ctx, store),
                actions_section(ctx),
                scope_section(ctx),
            ])
            .gated(enabled),
        ctx.subtab(BANS_TAB, "BtBans")
            .sections([
                bt_guard_bans::section(ctx),
                sources_section(ctx, store),
                report_section(ctx),
            ])
            .wide()
            .action(move |cx: &mut App| {
                let connected = add_store.read(cx).daemon_connected();
                let store = add_store.clone();
                let translator = translator.clone();
                row_button(
                    "bt-guard-add",
                    add_label.clone(),
                    ButtonVariant::Primary,
                    cx,
                )
                .disabled(!connected)
                .on_click(move |_, window, cx| {
                    bt_guard_add_dialog::open(store.clone(), translator.clone(), window, cx);
                })
                .into_any_element()
            }),
        ctx.subtab(EVENTS_TAB, "BtEvents")
            .section(bt_guard_events::section(ctx))
            .wide(),
    ]
}

/// 渲染期按需加载总览：闸门由 [`SettingsStore::load_bt_guard_state`] 置位，只读判定后才写 store。
pub(crate) fn ensure_state(store: &Entity<SettingsStore>, cx: &mut App) {
    if !store.read(cx).load_attempted(BT_GUARD_STATE_LOAD) {
        store.update(cx, |store, cx| store.load_bt_guard_state(cx));
    }
}

/// 随条件展开 / 收起的一行警示；条件不成立时也须渲染，收起才有过渡。
pub(crate) fn reveal_warning(
    key: &str,
    visible: bool,
    text: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let level = level_transition(
        SharedString::from(format!("{key}-level")),
        if visible { 1. } else { 0. },
        window,
        cx,
    );
    let theme = active_theme(cx);
    let color = theme.extended().colors.warning;
    let gap = theme.tokens().spacing.xxs;
    Reveal::new(
        SharedString::from(format!("{key}-reveal")),
        level,
        meta_text(cx)
            .pt(gap)
            .opacity(level)
            .text_color(color)
            .child(text),
    )
    .into_any_element()
}

/// 总开关关闭时停用 `row`，并在说明位置写原因。
fn require_guard(ctx: &SectionContext, enabled: bool, row: SettingsRow) -> SettingsRow {
    if enabled {
        row
    } else {
        row.disabled(true)
            .description(ctx.needs_on("BtGuardEnabled"))
    }
}

// ───────────────────────── 总开关与统计 ─────────────────────────

fn general_section(ctx: &SectionContext) -> SettingsSection {
    SettingsSection::new()
        .row(ctx.setting("BtGuardEnabled", ctx.daemon_switch("bt_guard_enabled")))
        .row(stats_row(ctx))
}

/// 运行状态（含各层条目数与重载）和今日四项统计。
fn stats_row(ctx: &SectionContext) -> SettingsRow {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let on = ctx.t("btGuardSessionOn");
    let off = ctx.t("btGuardSessionOff");
    let disabled_text = ctx.t("btGuardStatusDisabled");
    let loading = ctx.t("btGuardLoading");
    let failed = ctx.t("btGuardLoadFailed");
    let reload = ctx.t("btGuardReload");
    let labels = [
        ctx.t("setStatObserved"),
        ctx.t("setStatEnforced"),
        ctx.t("btGuardStatBlocked"),
        ctx.t("setStatRefused"),
    ];
    let mut row = SettingsRow::custom(move |_, key, window: &mut Window, cx: &mut App| {
        ensure_state(&store, cx);
        let theme = active_theme(cx);
        let extended = theme.extended().colors;
        let snapshot = store.read(cx);
        let busy = snapshot.is_busy("btGuardState");
        let (dot, headline, detail, stats) = match snapshot.bt_guard_state() {
            None => (
                extended.text_tertiary,
                if busy {
                    loading.clone()
                } else {
                    failed.clone()
                },
                None,
                Default::default(),
            ),
            Some(state) => {
                let (dot, headline) = if !state.enabled {
                    (extended.text_tertiary, disabled_text.clone())
                } else if state.session_active {
                    (extended.success, on.clone())
                } else {
                    (extended.warning, off.clone())
                };
                let counts = &state.counts;
                let summary = translator.text_with(
                    "btGuardCountsSummary",
                    &[
                        ("allow", &counts.allow.to_string()),
                        ("manual", &counts.manual.to_string()),
                        ("auto", &counts.auto.to_string()),
                        ("cloud", &counts.cloud.to_string()),
                        ("file", &counts.file.to_string()),
                    ],
                );
                (
                    dot,
                    headline,
                    Some(SharedString::from(summary)),
                    state.stats,
                )
            }
        };
        let values = [
            stats.today_observed.to_string(),
            stats.today_enforced.to_string(),
            stats.today_blocked_connections.to_string(),
            format_bytes(stats.today_refused_bytes),
        ];
        let dot = color_transition(SharedString::from(format!("{key}-dot")), dot, window, cx);
        let tokens = active_theme(cx).tokens().clone();
        let click_store = store.clone();
        let status = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(tokens.spacing.md)
            .child(
                v_flex()
                    .min_w_0()
                    .gap(tokens.spacing.xxs)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(tokens.spacing.xs)
                            .child(
                                div()
                                    .flex_none()
                                    .size(tokens.spacing.sm)
                                    .rounded_full()
                                    .bg(dot),
                            )
                            .child(body_text(cx).child(headline)),
                    )
                    .children(detail.map(|text| meta_text(cx).child(text))),
            )
            .child(
                row_loading_button(
                    "bt-guard-reload",
                    reload.clone(),
                    ButtonVariant::Secondary,
                    busy,
                    cx,
                )
                .on_click(move |_, _, cx| {
                    click_store.update(cx, |store, cx| store.reload_bt_guard(cx));
                }),
            );
        let cells =
            h_flex()
                .w_full()
                .gap(tokens.spacing.md)
                .children(labels.iter().zip(values).map(|(label, value)| {
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(tokens.spacing.xxs)
                        .child(
                            body_text(cx)
                                .truncate()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .font_features(fluxdown_ui_components::tabular_numbers())
                                .child(SharedString::from(value)),
                        )
                        .child(meta_text(cx).truncate().child(label.clone()))
                }));
        v_flex()
            .w_full()
            .gap(tokens.spacing.md)
            .child(status)
            .child(cells)
    })
    .keywords([ctx.t("btGuardTab"), ctx.t("btGuardKeywords")]);
    row.title = ctx.t("btGuardSectionStats");
    row
}

// ───────────────────────── 检测规则 / 限制方式 / 检测范围 ─────────────────────────

/// 规则处置下拉的三个值（云名单处置同一套枚举）。
fn rule_options(ctx: &SectionContext) -> Vec<(SharedString, SharedString)> {
    options(
        ctx,
        &[
            ("off", "btGuardModeOff"),
            ("observe", "setOptRuleObserve"),
            ("enforce", "setOptRuleEnforce"),
        ],
    )
}

/// 阈值是对应规则的从属行：规则不为「关闭」时展开。
fn rules_section(ctx: &SectionContext, store: &SettingsStore) -> SettingsSection {
    let on = |key: &str| store.daemon_str(key).trim() != "off";
    let rule = |name: &str, key: &'static str| {
        ctx.setting(name, ctx.daemon_dropdown(key, rule_options(ctx)))
    };
    let needs = |name: &str| ctx.t_with("setNeedsNot", &[("name", &ctx.t(&format!("set{name}")))]);
    ctx.section("GuardRules").rows([
        rule("BtGuardRuleFingerprint", "bt_guard_rule_fingerprint"),
        rule("BtGuardRuleExcessive", "bt_guard_rule_excessive").kids(
            on("bt_guard_rule_excessive"),
            needs("BtGuardRuleExcessive"),
            [
                ctx.setting(
                    "BtGuardExcessRatio",
                    ctx.daemon_number("bt_guard_excess_ratio_pct")
                        .unit(ctx.t("btGuardUnitPercent")),
                ),
                ctx.setting(
                    "BtGuardMinTorrent",
                    ctx.daemon_number("bt_guard_min_torrent_mib")
                        .unit(fluxdown_ui_components::size_units::labels()[2]),
                ),
            ],
        ),
        rule("BtGuardRuleRerequest", "bt_guard_rule_rerequest"),
        rule("BtGuardRuleRewind", "bt_guard_rule_rewind").kids(
            on("bt_guard_rule_rewind"),
            needs("BtGuardRuleRewind"),
            [ctx.setting(
                "BtGuardRewindTolerance",
                ctx.daemon_number("bt_guard_rewind_tolerance_pct")
                    .unit(ctx.t("btGuardUnitPercent")),
            )],
        ),
        rule("BtGuardRuleLag", "bt_guard_rule_lag"),
    ])
}

fn actions_section(ctx: &SectionContext) -> SettingsSection {
    let downloading = options(
        ctx,
        &[
            ("observe", "setOptRuleObserve"),
            ("throttle", "btGuardDownloadingActionThrottle"),
            ("choke", "btGuardActionChoke"),
            ("ban", "btGuardDownloadingActionBan"),
        ],
    );
    ctx.section("GuardActions").rows([
        ctx.setting(
            "BtGuardThrottleKib",
            ctx.daemon_number("bt_guard_throttle_kib")
                .unit(fluxdown_ui_components::size_units::rate_labels()[1]),
        ),
        ctx.setting(
            "BtGuardBanBaseHours",
            ctx.daemon_number("bt_guard_ban_base_hours")
                .unit(ctx.t("timeUnitHours")),
        ),
        ctx.setting(
            "BtGuardBanMaxDays",
            ctx.daemon_number("bt_guard_ban_max_days")
                .unit(ctx.t("timeUnitDays")),
        ),
        ctx.setting(
            "BtGuardDownloadingMaxAction",
            ctx.daemon_dropdown("bt_guard_downloading_max_action", downloading),
        ),
    ])
}

fn scope_section(ctx: &SectionContext) -> SettingsSection {
    ctx.section("GuardScope").rows([
        ctx.setting(
            "BtGuardSkipPrivate",
            ctx.daemon_switch("bt_guard_skip_private"),
        ),
        ctx.setting("BtGuardSkipLan", ctx.daemon_switch("bt_guard_skip_lan")),
        ctx.setting(
            "BtGuardIpv6Prefix",
            ctx.daemon_number("bt_guard_ipv6_prefix"),
        ),
    ])
}

// ───────────────────────── 名单来源 ─────────────────────────

fn sources_section(ctx: &SectionContext, store: &SettingsStore) -> SettingsSection {
    let enabled = store.daemon_bool("bt_guard_enabled");
    let cloud = require_guard(
        ctx,
        enabled,
        ctx.setting(
            "BtGuardCloudEnabled",
            ctx.daemon_switch("bt_guard_cloud_enabled"),
        ),
    )
    .kids(
        store.daemon_bool("bt_guard_cloud_enabled"),
        ctx.needs_on("BtGuardCloudEnabled"),
        [
            ctx.setting(
                "BtGuardCloudMode",
                ctx.daemon_dropdown("bt_guard_cloud_mode", rule_options(ctx)),
            ),
            cloud_status_row(ctx),
        ],
    );
    let filters = require_guard(
        ctx,
        enabled,
        subscription::list_item(
            ctx,
            "BtGuardFilterUrls",
            "btGuardFilterUrlsPlaceholder",
            "bt_guard_filter_urls",
            ListFormat::Lines,
        ),
    )
    .footer(filter_status(ctx));
    ctx.section("GuardSources").rows([cloud, filters])
}

/// 云名单状态行的各行文案（纯数据，渲染与测试分离）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CloudLine {
    Plain(String),
    Warning(String),
    Error(String),
}

/// 状态卡内容：序号 / 条目数 / 更新与过期时间 / 过期 / 最近错误 / 被拒原因。
pub(crate) fn cloud_lines(
    cloud: &BtGuardCloudStatusDto,
    translator: &fluxdown_ui_i18n::Translator,
    time: impl Fn(i64) -> String,
) -> Vec<CloudLine> {
    let mut lines = Vec::new();
    if cloud.sequence == 0 && cloud.updated_at <= 0 {
        lines.push(CloudLine::Plain(
            translator.text("btGuardCloudNone").to_owned(),
        ));
    } else {
        lines.push(CloudLine::Plain(translator.text_with(
            "btGuardCloudSequence",
            &[("n", &cloud.sequence.to_string())],
        )));
        lines.push(CloudLine::Plain(translator.text_with(
            "btGuardCloudEntries",
            &[
                ("entries", &cloud.entries.to_string()),
                ("rules", &cloud.client_rules.to_string()),
            ],
        )));
        if cloud.updated_at > 0 {
            lines.push(CloudLine::Plain(translator.text_with(
                "btGuardCloudUpdatedAt",
                &[("time", &time(cloud.updated_at))],
            )));
        }
        if cloud.expires_at > 0 {
            lines.push(CloudLine::Plain(translator.text_with(
                "btGuardCloudExpiresAt",
                &[("time", &time(cloud.expires_at))],
            )));
        }
    }
    if cloud.stale {
        lines.push(CloudLine::Warning(
            translator.text("btGuardCloudStale").to_owned(),
        ));
    }
    if let Some(error) = cloud
        .last_error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        lines.push(CloudLine::Error(
            translator.text_with("btGuardCloudLastError", &[("error", error)]),
        ));
    }
    if let Some(reason) = cloud
        .rejected_reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        lines.push(CloudLine::Warning(
            translator.text_with("btGuardCloudRejected", &[("reason", reason)]),
        ));
    }
    lines
}

fn cloud_status_row(ctx: &SectionContext) -> SettingsRow {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let attribution_title = ctx.t("btGuardCloudAttribution");
    let loading = ctx.t("btGuardLoading");
    SettingsRow::custom(move |_, _, _, cx: &mut App| {
        ensure_state(&store, cx);
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let extended = theme.extended();
        let Some(state) = store.read(cx).bt_guard_state() else {
            return meta_text(cx).child(loading.clone()).into_any_element();
        };
        let mut column = v_flex().w_full().gap(tokens.spacing.xxs);
        for line in cloud_lines(&state.cloud, &translator, format_unix) {
            column = column.child(match line {
                CloudLine::Plain(text) => meta_text(cx).child(SharedString::from(text)),
                CloudLine::Warning(text) => meta_text(cx)
                    .text_color(extended.colors.warning)
                    .child(SharedString::from(text)),
                CloudLine::Error(text) => meta_text(cx)
                    .text_color(tokens.colors.destructive)
                    .child(SharedString::from(text)),
            });
        }
        if !state.cloud.attribution.is_empty() {
            column = column.child(
                v_flex()
                    .pt(tokens.spacing.xs)
                    .gap(tokens.spacing.xxs)
                    .child(
                        meta_text(cx)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(attribution_title.clone()),
                    )
                    .children(
                        state
                            .cloud
                            .attribution
                            .iter()
                            .enumerate()
                            .map(|(index, line)| attribution_line(index, line, cx)),
                    ),
            );
        }
        column.into_any_element()
    })
    .keywords([
        ctx.t("setSecGuardSources"),
        ctx.t("btGuardCloudAttribution"),
    ])
}

/// 署名行：含 http(s) 链接时整行可点击打开（署名文本来自已验签的文档）。
fn attribution_line(index: usize, line: &str, cx: &App) -> AnyElement {
    let accent = active_theme(cx).tokens().colors.primary;
    let text = SharedString::from(line.to_owned());
    match attribution_url(line).map(str::to_owned) {
        Some(url) => meta_text(cx)
            .id(SharedString::from(format!("bt-guard-attribution-{index}")))
            .cursor_pointer()
            .text_color(accent)
            .hover(|style| style.underline())
            .on_click(move |_, _, cx| cx.open_url(&url))
            .child(text)
            .into_any_element(),
        None => meta_text(cx).child(text).into_any_element(),
    }
}

/// 订阅状态一行的文案：`条目数 · 更新时间 / 尚未更新`，失败时追加错误。
pub(crate) fn filter_source_status(
    source: &BtGuardFilterSourceDto,
    translator: &fluxdown_ui_i18n::Translator,
    time: impl Fn(i64) -> String,
) -> (String, bool) {
    let entries = translator.text_with(
        "btGuardFilterEntries",
        &[("n", &source.entries.to_string())],
    );
    let updated = if source.updated_at > 0 {
        translator.text_with(
            "btGuardFilterUpdatedAt",
            &[("time", &time(source.updated_at))],
        )
    } else {
        translator.text("btGuardFilterNeverUpdated").to_owned()
    };
    let error = source
        .error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty());
    match error {
        Some(error) => (
            format!(
                "{entries} · {updated} · {}",
                translator.text_with("btGuardFilterFailed", &[("error", error)])
            ),
            true,
        ),
        None if !source.ok && source.updated_at <= 0 => (updated, false),
        None => (format!("{entries} · {updated}"), false),
    }
}

/// 订阅地址下方的逐源状态与「立即更新」。
fn filter_status(
    ctx: &SectionContext,
) -> impl Fn(bool, &SharedString, &mut Window, &mut App) -> Div + 'static {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    let empty = ctx.t("btGuardFilterEmpty");
    let refresh = ctx.t("btGuardFilterRefresh");
    let refreshing = ctx.t("btGuardFilterRefreshing");
    move |disabled, _, _, cx: &mut App| {
        ensure_state(&store, cx);
        let theme = active_theme(cx);
        let tokens = theme.tokens();
        let sources = store
            .read(cx)
            .bt_guard_state()
            .map(|state| state.filter_sources.as_slice())
            .unwrap_or_default();
        let busy = store.read(cx).is_busy("btGuardFilterRefresh");
        let click_store = store.clone();
        let mut list = v_flex().flex_1().min_w_0().gap(tokens.spacing.xs);
        if sources.is_empty() {
            list = list.child(meta_text(cx).child(empty.clone()));
        }
        for source in sources {
            let (status, failed) = filter_source_status(source, &translator, format_unix);
            list = list.child(
                v_flex()
                    .min_w_0()
                    .gap(tokens.spacing.xxs)
                    .child(
                        body_text(cx)
                            .truncate()
                            .text_ellipsis_middle()
                            .font_family(tokens.typography.mono.clone())
                            .child(SharedString::from(source.url.clone())),
                    )
                    .child(
                        meta_text(cx)
                            .when(failed, |text| text.text_color(tokens.colors.destructive))
                            .child(SharedString::from(status)),
                    ),
            );
        }
        h_flex()
            .w_full()
            .items_start()
            .justify_between()
            .gap(tokens.spacing.md)
            .child(list)
            .child(
                row_loading_button(
                    "bt-guard-filter-refresh",
                    if busy {
                        refreshing.clone()
                    } else {
                        refresh.clone()
                    },
                    ButtonVariant::Secondary,
                    busy,
                    cx,
                )
                .disabled(disabled || busy || sources.is_empty())
                .on_click(move |_, _, cx| {
                    click_store.update(cx, |store, cx| store.refresh_bt_guard_filter_sources(cx));
                }),
            )
    }
}

// ───────────────────────── 证据上报 ─────────────────────────

fn report_section(ctx: &SectionContext) -> SettingsSection {
    let store = ctx.store();
    let login = ctx.t("btGuardReportLoginRequired");
    SettingsSection::new().row(
        ctx.setting("BtGuardReportEnabled", report_switch(ctx))
            .footer(move |_, key, window, cx: &mut App| {
                let signed_out = store.read(cx).session().is_none();
                reveal_warning(key, signed_out, login.clone(), window, cx)
            }),
    )
}

/// 上报开关：开启需要已登录并先经显式同意；关闭随时可用。
fn report_switch(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    Control::custom(move |disabled, key, _window: &mut Window, cx: &mut App| {
        let snapshot = store.read(cx);
        let on = snapshot.daemon_bool(REPORT_KEY);
        let signed_in = snapshot.session().is_some();
        let click_store = store.clone();
        let translator = translator.clone();
        Switch::new(SharedString::from(format!("{key}-switch")))
            .checked(on)
            .disabled(disabled || (!on && !signed_in))
            .on_click(move |checked: &bool, window, cx| {
                if *checked {
                    confirm_report(click_store.clone(), &translator, window, cx);
                } else {
                    click_store.update(cx, |store, cx| {
                        store.set_daemon_bool(REPORT_KEY, false, cx);
                    });
                }
            })
    })
}

/// 开启上报前的显式同意：说明上报与不上报的内容，确认后才写入设置。
fn confirm_report(
    store: Entity<SettingsStore>,
    translator: &fluxdown_ui_i18n::Translator,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(translator.text("btGuardReportConsentTitle").to_owned());
    let body = SharedString::from(translator.text("btGuardReportConsentBody").to_owned());
    let cancel = SharedString::from(translator.text("cancel").to_owned());
    let confirm = SharedString::from(translator.text("btGuardReportConsentConfirm").to_owned());
    window.open_alert_dialog(cx, move |alert, _, cx| {
        let store = store.clone();
        alert
            .title(dialog_title(title.clone(), cx))
            .description(body.clone())
            .footer(fluxdown_ui_components::dialog_footer(
                Some(cancel.clone()),
                confirm.clone(),
                DialogIntent::Confirm,
                cx,
            ))
            .on_ok(move |_, _, cx| {
                store.update(cx, |store, cx| store.set_daemon_bool(REPORT_KEY, true, cx));
                true
            })
    });
}

/// `{prefix}{CamelValue}` 的翻译；目录里没有该值（旧客户端遇到新枚举）时显示原始值。
pub(crate) fn label_or_raw(
    translator: &fluxdown_ui_i18n::Translator,
    prefix: &str,
    value: &str,
) -> SharedString {
    let key = format!("{prefix}{}", super::camel(value));
    let text = translator.text(&key);
    SharedString::from(if text == key {
        value.to_owned()
    } else {
        text.to_owned()
    })
}

/// 动作小标签：封禁用危险色，限速 / 停止上传用警示色，放行用成功色，其余中性。
pub(crate) fn action_chip(action: &str, label: SharedString, cx: &App) -> Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let extended = theme.extended();
    let color = match action {
        "ban" | "banned" => tokens.colors.destructive,
        "choke" | "throttle" | "enforce" => extended.colors.warning,
        "allow" => extended.colors.success,
        _ => tokens.colors.muted_foreground,
    };
    tone_chip(color, label, cx)
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{BtGuardCloudStatusDto, BtGuardFilterSourceDto};
    use fluxdown_ui_i18n::I18nCatalog;

    use super::{CloudLine, cloud_lines, filter_source_status};

    fn translator() -> fluxdown_ui_i18n::Translator {
        let catalog = I18nCatalog::load_embedded().unwrap_or_else(|e| panic!("{e}"));
        catalog.translator("en")
    }

    fn time(secs: i64) -> String {
        format!("T{secs}")
    }

    #[test]
    fn empty_cloud_shows_only_the_placeholder() {
        let lines = cloud_lines(&BtGuardCloudStatusDto::default(), &translator(), time);
        assert_eq!(
            lines,
            vec![CloudLine::Plain("No blocklist has been loaded yet".into())]
        );
    }

    #[test]
    fn loaded_cloud_lists_version_counts_and_times() {
        let cloud = BtGuardCloudStatusDto {
            sequence: 42,
            updated_at: 100,
            expires_at: 200,
            entries: 1500,
            client_rules: 7,
            ..BtGuardCloudStatusDto::default()
        };
        let lines = cloud_lines(&cloud, &translator(), time);
        assert_eq!(
            lines,
            vec![
                CloudLine::Plain("Version 42".into()),
                CloudLine::Plain("1500 IP entries · 7 client rules".into()),
                CloudLine::Plain("Updated T100".into()),
                CloudLine::Plain("Valid until T200".into()),
            ]
        );
    }

    #[test]
    fn stale_error_and_rejection_are_flagged_separately() {
        let cloud = BtGuardCloudStatusDto {
            sequence: 1,
            updated_at: 5,
            stale: true,
            last_error: Some("  timeout ".into()),
            rejected_reason: Some("sequence rollback".into()),
            ..BtGuardCloudStatusDto::default()
        };
        let lines = cloud_lines(&cloud, &translator(), time);
        assert!(lines.contains(&CloudLine::Warning(
            "Expired — the cloud layer is paused until a new list arrives".into()
        )));
        assert!(lines.contains(&CloudLine::Error("Last refresh failed: timeout".into())));
        assert!(lines.contains(&CloudLine::Warning(
            "The latest list was rejected: sequence rollback".into()
        )));
        // 空白错误文本不产生空行。
        let blank = BtGuardCloudStatusDto {
            last_error: Some("   ".into()),
            ..cloud
        };
        assert!(
            !cloud_lines(&blank, &translator(), time)
                .iter()
                .any(|line| matches!(line, CloudLine::Error(_)))
        );
    }

    #[test]
    fn filter_status_covers_never_ok_and_failed() {
        let t = translator();
        let never = BtGuardFilterSourceDto {
            url: "https://a".into(),
            ..BtGuardFilterSourceDto::default()
        };
        assert_eq!(
            filter_source_status(&never, &t, time),
            ("not updated yet".to_owned(), false)
        );
        let ok = BtGuardFilterSourceDto {
            ok: true,
            entries: 12,
            updated_at: 9,
            ..never.clone()
        };
        assert_eq!(
            filter_source_status(&ok, &t, time),
            ("12 entries · updated T9".to_owned(), false)
        );
        let failed = BtGuardFilterSourceDto {
            error: Some("HTTP 500".into()),
            ..ok
        };
        assert_eq!(
            filter_source_status(&failed, &t, time),
            (
                "12 entries · updated T9 · failed: HTTP 500".to_owned(),
                true
            )
        );
    }
}
