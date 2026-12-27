//! 速度与连接：限速、线程，加速、游戏模式与 aria2 选项子页。

use fluxdown_protocol::{HIGH_SEGMENTS_WARN_ABOVE, SEVERE_SEGMENTS_WARN_ABOVE};
use fluxdown_ui_components::{CalloutTone, FluxIcon, RevealCallout};
use fluxdown_ui_i18n::Translator;
use gpui::{App, SharedString, Window};

use super::{SectionContext, aria2_options, auto_quantity, rate_limit};
use crate::ui::{Control, Explain, NavGroup, SettingsPage, SettingsSection, SettingsTab};

const PAGE: &str = "speed";
const BOOST_TAB: &str = "boost";
const GAME_TAB: &str = "game";
const ARIA2_TAB: &str = "aria2";

const GAME_MODE_ENABLED_PREF: &str = "desktop.game_mode.enabled";

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    let store = ctx.store.read(cx);
    let game_mode = store.pref_bool(GAME_MODE_ENABLED_PREF, false);
    let boost = if store.daemon_bool("cdn_crowd_enabled") {
        ctx.t("setSubBoostCdnOn")
    } else {
        ctx.t("setValueOff")
    };
    ctx.page(PAGE, NavGroup::Download, "Speed", FluxIcon::Gauge)
        .sections([
            limit_section(ctx),
            connection_section(ctx, cx),
            SettingsSection::new()
                .row(ctx.subpage(PAGE, BOOST_TAB, "Boost", boost))
                .row(ctx.subpage(PAGE, GAME_TAB, "Game", ctx.on_off(game_mode)))
                .row(ctx.subpage(PAGE, ARIA2_TAB, "Aria2", "")),
        ])
        .tab(boost_tab(ctx, cx))
        .tab(game_mode_tab(ctx, game_mode))
        .tab(aria2_options::tab(ctx, ARIA2_TAB))
}

fn limit_section(ctx: &SectionContext) -> SettingsSection {
    let limit = |name: &str, key: &'static str, unit_key: &'static str| {
        ctx.setting(name, rate_limit::control(ctx, key, unit_key))
            .footer(rate_limit::slider(
                ctx,
                key,
                unit_key,
                ctx.t(&format!("set{name}")),
            ))
    };
    ctx.section("Limits")
        .row(limit("SpeedLimit", "speed_limit_bytes", "speed_limit_unit"))
        .row(limit(
            "UploadLimit",
            "upload_limit_bytes",
            "upload_limit_unit",
        ))
}

fn connection_section(ctx: &SectionContext, cx: &App) -> SettingsSection {
    let auto_segments = ctx.store.read(cx).daemon_i64("default_segments") == 0;
    ctx.section("Connection").row(
        ctx.setting(
            "DefaultThreads",
            auto_quantity::control(ctx, "default_segments", "default_segments_custom", 16),
        )
        .footer(threads_risk_footer(ctx))
        .kids(
            auto_segments,
            ctx.needs_value("DefaultThreads", &ctx.t("auto")),
            [ctx.setting(
                "AutoMaxConnections",
                ctx.daemon_number("auto_max_connections"),
            )],
        ),
    )
}

fn boost_tab(ctx: &SectionContext, cx: &App) -> SettingsTab {
    let cdn_multi = ctx.store.read(cx).daemon_bool("cdn_multi_enabled");
    ctx.subtab(BOOST_TAB, "Boost").section(
        SettingsSection::new()
            .row(ctx.setting("CdnCrowdEnabled", ctx.daemon_switch("cdn_crowd_enabled")))
            .row(
                ctx.setting("CdnMultiEnabled", ctx.daemon_switch("cdn_multi_enabled"))
                    .kids(
                        cdn_multi,
                        ctx.needs_on("CdnMultiEnabled"),
                        [ctx.setting(
                            "CdnMaxNodes",
                            auto_quantity::control(ctx, "cdn_max_nodes", "cdn_max_nodes_custom", 2),
                        )],
                    ),
            )
            .row(
                ctx.setting("MultiNicEnabled", ctx.daemon_switch("multi_nic_enabled"))
                    .explain(Explain {
                        hint: ctx.t("multiNicHelpHint"),
                        title: ctx.t("multiNicHelpTitle"),
                        body: ctx.t("multiNicHelp"),
                        close: ctx.t("close"),
                    }),
            ),
    )
}

/// 游戏模式（高负载自动限速）：全部为设备本地偏好，不参与云同步。限速在状态栏手动开启
/// 游戏模式时同样生效，因此不随「自动开启」停用。
fn game_mode_tab(ctx: &SectionContext, enabled: bool) -> SettingsTab {
    ctx.subtab(GAME_TAB, "Game").sections([
        SettingsSection::new().row(
            ctx.setting(
                "GameModeAutoEnabled",
                ctx.pref_switch(GAME_MODE_ENABLED_PREF, false),
            )
            .kids(
                enabled,
                ctx.needs_on("GameModeAutoEnabled"),
                [
                    ctx.setting(
                        "GameModeCpuThreshold",
                        pref_percent_control(ctx, "desktop.game_mode.cpu_threshold", 20, 95, 70),
                    ),
                    ctx.setting(
                        "GameModeMemoryThreshold",
                        pref_percent_control(ctx, "desktop.game_mode.memory_threshold", 0, 95, 0),
                    ),
                ],
            ),
        ),
        ctx.section("GameLimits")
            .row(ctx.setting(
                "GameModeDownloadLimit",
                rate_limit::pref_control(
                    ctx,
                    "desktop.game_mode.download_limit_bytes",
                    "game_mode_download_limit_unit",
                    2 * 1024 * 1024,
                ),
            ))
            .row(ctx.setting(
                "GameModeUploadLimit",
                rate_limit::pref_control(
                    ctx,
                    "desktop.game_mode.upload_limit_bytes",
                    "game_mode_upload_limit_unit",
                    256 * 1024,
                ),
            )),
    ])
}

/// 百分比整数本地偏好输入（如 CPU / 内存触发阈值）。
fn pref_percent_control(
    ctx: &SectionContext,
    key: &'static str,
    min: u8,
    max: u8,
    default: u8,
) -> Control {
    let get = ctx.store();
    let set = ctx.store();
    Control::number(
        f64::from(min),
        f64::from(max),
        5.0,
        move |cx: &App| {
            let raw = get
                .read(cx)
                .pref(key)
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(default);
            f64::from(raw.clamp(min, max))
        },
        move |value, cx: &mut App| {
            let rounded = (value.round().clamp(f64::from(min), f64::from(max))) as u8;
            // 内存阈值允许 0（关闭）或 50..=95；输入 1..50 时自动提升到 50，与 agent 侧规则一致。
            let normalized = if min == 0 && rounded > 0 && rounded < 50 {
                50
            } else {
                rounded
            };
            set.update(cx, |store, cx| {
                store.set_pref(key, serde_json::json!(normalized), cx);
            });
        },
    )
    .unit("%")
}

/// 「每个任务的线程数」行下方的风险提示：值 > [`HIGH_SEGMENTS_WARN_ABOVE`] 时展开，
/// > [`SEVERE_SEGMENTS_WARN_ABOVE`] 升级为危险档；每帧读取 store，输入即时联动。
fn threads_risk_footer(
    ctx: &SectionContext,
) -> impl Fn(bool, &SharedString, &mut Window, &mut App) -> RevealCallout + 'static {
    let store = ctx.store();
    let translator = ctx.translator.clone();
    move |_, key, _, cx| {
        let segments = store.read(cx).daemon_i64("default_segments");
        threads_risk_callout(
            SharedString::from(format!("{key}-risk")),
            segments,
            &translator,
        )
    }
}

fn threads_risk_callout(id: SharedString, segments: i64, translator: &Translator) -> RevealCallout {
    let severe = segments > i64::from(SEVERE_SEGMENTS_WARN_ABOVE);
    let (tone, title_key, desc_key) = if severe {
        (
            CalloutTone::Danger,
            "threadsRiskSevereTitle",
            "threadsRiskSevereDesc",
        )
    } else {
        (CalloutTone::Warning, "threadsRiskTitle", "threadsRiskDesc")
    };
    let count = segments.to_string();
    let limit = HIGH_SEGMENTS_WARN_ABOVE.to_string();
    RevealCallout::new(
        id,
        segments > i64::from(HIGH_SEGMENTS_WARN_ABOVE),
        tone,
        translator.text(title_key).to_owned(),
        translator.text_with(desc_key, &[("count", &count), ("limit", &limit)]),
    )
}
