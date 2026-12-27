//! 代理：模式与各模式状态；子页为代理服务器、按网站设置、按协议设置。

use fluxdown_protocol::method;
use fluxdown_protocol::proxy_rules::{
    PROXY_RULES_KEY, enabled_proxy_rule_count, proxy_display_endpoint,
};
use fluxdown_ui_components::{
    ButtonVariant, ControlExt as _, FluxIcon, Reveal, level_transition, loading_button,
};
use fluxdown_ui_theme::active_theme;
use gpui::prelude::FluentBuilder as _;
use gpui::{App, AppContext as _, Entity, ParentElement, SharedString, Styled, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{Icon, h_flex};
use serde_json::json;

use super::{SectionContext, proxy_rules};
use crate::store::rpc_error_text;
use crate::ui::{
    Control, NavGroup, SettingsPage, SettingsRow, SettingsSection, SettingsTab, WIDE_CONTROL_WIDTH,
    body_text, meta_text,
};

const PAGE: &str = "proxy";
const SERVER_TAB: &str = "server";
const RULES_TAB: &str = "rules";
const PROTOCOLS_TAB: &str = "protocols";

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    let mode = ctx.store.read(cx).daemon_str("proxy_mode");
    if mode == "system"
        && ctx.store.read(cx).system_proxy().is_none()
        && !ctx.store.read(cx).load_attempted("systemProxy")
        && ctx
            .store
            .update(cx, |store, _| store.begin_load("systemProxy"))
    {
        ctx.store
            .update(cx, |store, cx| store.load_system_proxy(cx));
    }
    let store = ctx.store.read(cx);
    let server = if store.daemon_str("proxy_host").trim().is_empty() {
        ctx.t("setValueUnset")
    } else {
        SharedString::from(
            proxy_rules::manual_endpoint(store)
                .trim_end_matches(':')
                .to_owned(),
        )
    };
    let rule_count = enabled_proxy_rule_count(&store.daemon_str(PROXY_RULES_KEY));
    let rules = if rule_count == 0 {
        ctx.t("setValueUnset")
    } else {
        ctx.t_count("setValueRules", rule_count)
    };
    let bt = ctx.t(if store.daemon_bool("bt_proxy_enabled") {
        "setValueBtProxy"
    } else {
        "setValueBtDirect"
    });

    ctx.page(PAGE, NavGroup::Network, "Network", FluxIcon::Network)
        .sections([
            SettingsSection::new()
                .row(mode_row(ctx, &mode, cx))
                .row(ctx.subpage(PAGE, SERVER_TAB, "ProxyServer", server)),
            SettingsSection::new()
                .row(ctx.subpage(PAGE, RULES_TAB, "ProxyRules", rules))
                .row(ctx.subpage(PAGE, PROTOCOLS_TAB, "ProxyProtocols", bt)),
        ])
        .tab(server_tab(ctx))
        .tab(
            ctx.subtab(RULES_TAB, "ProxyRules")
                .action(proxy_rules::add_action(ctx))
                .sections(proxy_rules::sections(ctx)),
        )
        .tab(protocols_tab(ctx, cx))
}

/// 代理模式；系统代理模式下分叉展开只读的检测结果。
fn mode_row(ctx: &SectionContext, mode: &str, cx: &App) -> SettingsRow {
    let options = vec![
        (SharedString::from("auto"), ctx.t("proxyModeAuto")),
        (SharedString::from("none"), ctx.t("proxyModeNone")),
        (SharedString::from("system"), ctx.t("proxyModeSystem")),
        (SharedString::from("manual"), ctx.t("setOptProxyManual")),
    ];
    let get = ctx.store();
    let set = ctx.store();
    let control = ctx.synced(
        "proxy_mode",
        Control::dropdown(
            options,
            move |cx: &App| SharedString::from(get.read(cx).daemon_str("proxy_mode")),
            move |value: SharedString, cx: &mut App| {
                set.update(cx, |store, cx| {
                    store.set_daemon("proxy_mode", value.to_string(), cx);
                    // 切到系统代理模式时立即重新检测（系统设置可能在两次切换之间变化）。
                    if value.as_ref() == "system" && !store.in_flight("systemProxy") {
                        store.load_system_proxy(cx);
                    }
                });
            },
        ),
    );
    ctx.setting("ProxySettings", control).kids(
        mode == "system",
        ctx.needs_value("ProxySettings", &ctx.t("proxyModeSystem")),
        system_rows(ctx, cx),
    )
}

/// 系统代理：检测状态 + 只读详情。
fn system_rows(ctx: &SectionContext, cx: &App) -> Vec<SettingsRow> {
    let store = ctx.store.read(cx);
    let busy = store.is_busy("systemProxy");
    let snapshot = store.system_proxy();
    let status = ctx.t(match snapshot {
        _ if busy => "proxySystemDetecting",
        Some(dto) if dto.detected => "proxySystemDetected",
        Some(_) => "proxySystemNotConfigured",
        None => "proxySystemDetecting",
    });
    let mut rows = vec![SettingsRow::custom(move |_, _, _, cx: &mut App| {
        info_line(status.clone(), cx)
    })];
    if let Some(dto) = snapshot
        && dto.detected
        && !busy
    {
        let mut readonly = |name: &str, value: String| {
            rows.push(ctx.setting(name, readonly_control(SharedString::from(value))));
        };
        readonly("ProxyType", dto.proxy_type.to_uppercase());
        readonly("ProxyHost", dto.host.clone());
        readonly("ProxyPort", dto.port.to_string());
        if !dto.no_list.is_empty() {
            readonly("ProxyNoList", dto.no_list.clone());
        }
        rows.push(ctx.setting(
            "ProxyTestConnection",
            test_control(ctx, ProxyTestSource::System),
        ));
    }
    rows
}

/// 手动代理服务器：任何模式下都可编辑——「自动」把它当备选路径，网站规则与任务的「手动代理」也读它。
fn server_tab(ctx: &SectionContext) -> SettingsTab {
    let types = vec![
        (SharedString::from("http"), SharedString::from("HTTP")),
        (SharedString::from("https"), SharedString::from("HTTPS")),
        (SharedString::from("socks4"), SharedString::from("SOCKS4")),
        (SharedString::from("socks5"), SharedString::from("SOCKS5")),
    ];
    ctx.subtab(SERVER_TAB, "ProxyServer")
        .section(
            SettingsSection::new()
                .subtitle(ctx.t("setSubProxyServerNote"))
                .row(ctx.setting("ProxyType", ctx.daemon_dropdown("proxy_type", types)))
                .row(ctx.setting("ProxyHost", ctx.daemon_input("proxy_host")))
                .row(ctx.setting(
                    "ProxyPort",
                    ctx.synced("proxy_port", proxy_port_control(ctx)),
                ))
                .row(ctx.setting("ProxyUsername", ctx.daemon_input("proxy_username")))
                .row(ctx.setting("ProxyPassword", ctx.daemon_secret_input("proxy_password")))
                .row(
                    ctx.setting("ProxyNoList", ctx.daemon_input("proxy_no_list"))
                        .vertical(),
                ),
        )
        .section(SettingsSection::new().row(ctx.setting(
            "ProxyTestConnection",
            test_control(ctx, ProxyTestSource::Manual),
        )))
}

/// BitTorrent 走代理 + 各协议独立出口。
fn protocols_tab(ctx: &SectionContext, cx: &App) -> SettingsTab {
    let store = ctx.store.read(cx);
    let row = |key: &'static str, name: &str, help: Option<&str>| {
        let mut row = ctx.setting(name, ctx.daemon_secret_input(key));
        if let Some(help) = help {
            row = row.help(ctx.t(help));
        }
        // 密文框看不出已填内容：说明位置回显去掉账号密码的端点。
        let endpoint = proxy_display_endpoint(&store.daemon_str(key));
        if !endpoint.is_empty() {
            let description = match &row.description {
                Some(base) => format!("{base} · {endpoint}"),
                None => endpoint,
            };
            row = row.description(description);
        }
        row
    };
    ctx.subtab(PROTOCOLS_TAB, "ProxyProtocols")
        .section(
            SettingsSection::new()
                .title(ctx.t("setPageBt"))
                .row(bt_row(ctx, cx)),
        )
        .section(
            ctx.section("ProtocolProxy")
                .width(WIDE_CONTROL_WIDTH)
                .row(row(
                    "proxy_protocol_http",
                    "ProxyProtocolHttp",
                    Some("proxyProtocolUrlHint"),
                ))
                .row(row("proxy_protocol_ftp", "ProxyProtocolFtp", None))
                .row(row("proxy_protocol_hls", "ProxyProtocolHls", None))
                .row(row("proxy_protocol_dash", "ProxyProtocolDash", None))
                .row(row(
                    "proxy_protocol_bt",
                    "ProxyProtocolBt",
                    Some("proxyProtocolBtUrlHint"),
                ))
                .row(row("proxy_protocol_ed2k", "ProxyProtocolEd2k", None)),
        )
}

/// BT 代理总开关，从属代理来源与节点连接，行下附一条随配置变化的提示。
fn bt_row(ctx: &SectionContext, cx: &App) -> SettingsRow {
    let store = ctx.store.read(cx);
    let enabled = store.daemon_bool("bt_proxy_enabled");
    let hint = enabled
        .then(|| {
            bt_proxy_hint(
                &store.daemon_str("bt_proxy_source"),
                &store.daemon_str("proxy_type"),
                &store.daemon_str("proxy_host"),
                &store.daemon_str("proxy_port"),
            )
        })
        .flatten()
        .map(|key| ctx.t(key));
    ctx.setting("BtProxyEnabled", ctx.daemon_switch("bt_proxy_enabled"))
        .footer(move |_, key, window, cx| {
            reveal_note(
                SharedString::from(format!("{key}-hint")),
                hint.clone(),
                window,
                cx,
            )
        })
        .kids(
            enabled,
            ctx.needs_on("BtProxyEnabled"),
            [
                ctx.setting(
                    "BtProxySource",
                    ctx.daemon_enum_dropdown("bt_proxy_source", "btProxySource"),
                ),
                ctx.setting("BtProxyPeers", ctx.daemon_switch("bt_proxy_peers")),
            ],
        )
}

/// BT 代理提示（i18n 键）。系统代理来源：说明检测时机与生效方式。手动代理来源：未配置服务器
/// 优先，其次是 BT 不支持 / 无法转发 UDP 的类型；SOCKS5 无提示。
fn bt_proxy_hint(source: &str, proxy_type: &str, host: &str, port: &str) -> Option<&'static str> {
    if source == "system" {
        return Some("btProxySystemNote");
    }
    if host.trim().is_empty() || port.trim().is_empty() {
        return Some("btProxyNoServer");
    }
    match proxy_type {
        "https" => Some("btProxyUnsupportedType"),
        "http" | "socks4" => Some("btProxyNoUdp"),
        _ => None,
    }
}

struct PortSlot {
    input: Entity<InputState>,
    /// 最近一次与 store 对齐的值；store 变化（同步 / 外部改动）时才回写输入框。
    last_synced: SharedString,
    _subscription: gpui::Subscription,
}

/// 输入中：只保留数字；空串或 `1..=65535` 内的值立即提交，越界（`0`、`70000`）留待失焦。
fn live_port(text: &str) -> Option<String> {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return Some(digits);
    }
    digits
        .parse::<u32>()
        .is_ok_and(|port| (1..=65535).contains(&port))
        .then_some(digits)
}

/// 失焦 / 回车：越界钳到 `1..=65535`（位数过长视同超上限），空串保持为空（未配置）。
fn settle_port(text: &str) -> String {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return digits;
    }
    digits
        .parse::<u32>()
        .map_or(65535, |port| port.clamp(1, 65535))
        .to_string()
}

/// 端口号输入：过滤非数字字符；越界值在失焦 / 回车时才夹取到 `1..=65535`，输入中可自由删改。
fn proxy_port_control(ctx: &SectionContext) -> Control {
    let store = ctx.store();
    Control::field(
        move |disabled, key, width, window: &mut Window, cx: &mut App| {
            let value = SharedString::from(store.read(cx).daemon_str("proxy_port"));
            let slot = window.use_keyed_state(SharedString::from(format!("{key}-port")), cx, {
                let store = store.clone();
                let value = value.clone();
                move |window, cx| {
                    let input =
                        cx.new(|cx| InputState::new(window, cx).default_value(value.clone()));
                    let _subscription = cx.subscribe_in(
                        &input,
                        window,
                        move |slot: &mut PortSlot, input, event: &InputEvent, window, cx| {
                            let text = input.read(cx).value();
                            let next = match event {
                                InputEvent::Change => live_port(&text),
                                InputEvent::Blur | InputEvent::PressEnter { .. } => {
                                    Some(settle_port(&text))
                                }
                                _ => None,
                            };
                            let Some(next) = next else {
                                return;
                            };
                            let next = SharedString::from(next);
                            if next != text {
                                input.update(cx, |input, cx| {
                                    input.set_value(next.clone(), window, cx);
                                });
                            }
                            if next != slot.last_synced {
                                slot.last_synced = next.clone();
                                store.update(cx, |store, cx| {
                                    store.set_daemon("proxy_port", next.to_string(), cx);
                                });
                            }
                        },
                    );
                    PortSlot {
                        input,
                        last_synced: value,
                        _subscription,
                    }
                }
            });
            slot.update(cx, |slot, cx| {
                if slot.last_synced != value {
                    slot.last_synced = value.clone();
                    slot.input
                        .update(cx, |input, cx| input.set_value(value, window, cx));
                }
            });
            Input::new(&slot.read(cx).input)
                .control(cx)
                .disabled(disabled)
                .map(|this| match width {
                    Some(width) => this.w(width),
                    None => this.w_full(),
                })
        },
    )
}

/// 只读值展示（禁用态，不可编辑）。
fn readonly_control(value: SharedString) -> Control {
    Control::custom(move |_disabled, _key, _window, cx: &mut App| {
        let tokens = active_theme(cx).tokens();
        body_text(cx)
            .text_color(tokens.colors.muted_foreground)
            .child(value.clone())
    })
}

/// info 图标 + 说明文字的整行（无标题/控件结构）。
pub(super) fn info_line(text: SharedString, cx: &mut App) -> gpui::Div {
    let theme = active_theme(cx);
    let tokens = theme.tokens();
    let extended = theme.extended();
    h_flex()
        .gap(tokens.spacing.sm)
        .items_center()
        .child(
            Icon::new(FluxIcon::Info)
                .size(extended.icon.md)
                .text_color(extended.colors.text_tertiary),
        )
        .child(meta_text(cx).flex_1().min_w_0().child(text))
}

/// 随条件出现与收起的说明行（高度与透明度过渡）；收起过程中保留最后一次的文字。
/// 每帧都要渲染，`None` 即收起。
pub(super) fn reveal_note(
    id: SharedString,
    text: Option<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> Reveal {
    let shown = window.use_keyed_state(SharedString::from(format!("{id}-text")), cx, |_, _| {
        SharedString::default()
    });
    if let Some(text) = &text
        && shown.read(cx) != text
    {
        let text = text.clone();
        shown.update(cx, |shown, _| *shown = text);
    }
    let progress = level_transition(
        SharedString::from(format!("{id}-progress")),
        if text.is_some() { 1. } else { 0. },
        window,
        cx,
    );
    let line = (progress > 0.).then(|| {
        let padding = active_theme(cx).tokens().spacing.xs;
        let text = shown.read(cx).clone();
        info_line(text, cx).opacity(progress).py(padding)
    });
    Reveal::new(id, progress, div().w_full().children(line))
}

#[derive(Clone, Copy)]
enum ProxyTestSource {
    Manual,
    System,
}

impl ProxyTestSource {
    /// 手动（代理服务器子页）与系统（主页面）两行的按钮 id、忙碌键与结果键各自独立。
    fn keys(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Manual => (
                "proxy-test-manual",
                "proxyTestManual",
                "proxy_test_result_manual",
            ),
            Self::System => (
                "proxy-test-system",
                "proxyTestSystem",
                "proxy_test_result_system",
            ),
        }
    }
}

fn test_control(ctx: &SectionContext, source: ProxyTestSource) -> Control {
    let store = ctx.store();
    let label = ctx.t("setActionTest");
    let testing = ctx.t("proxyTesting");
    let translator = ctx.translator.clone();
    let (button_id, busy_key, result_key) = source.keys();
    Control::custom(move |disabled, key, window, cx: &mut App| {
        let busy = store.read(cx).is_busy(busy_key);
        let result = store
            .read(cx)
            .transient(result_key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let visible = level_transition(
            SharedString::from(format!("{key}-result")),
            if result.is_some() { 1. } else { 0. },
            window,
            cx,
        );
        let click_store = store.clone();
        h_flex()
            .gap(active_theme(cx).tokens().spacing.sm)
            .items_center()
            .child(
                meta_text(cx)
                    .opacity(visible)
                    .child(SharedString::from(result.unwrap_or_default())),
            )
            .child(
                loading_button(
                    button_id,
                    if busy { testing.clone() } else { label.clone() },
                    ButtonVariant::Secondary,
                    busy,
                    cx,
                )
                .disabled(disabled || busy)
                .on_click({
                    let translator = translator.clone();
                    move |_, _, cx| {
                        let translator = translator.clone();
                        click_store.update(cx, |store, cx| {
                            let params = match source {
                                ProxyTestSource::Manual => json!({
                                    "proxyType": store.daemon_str("proxy_type"),
                                    "host": store.daemon_str("proxy_host"),
                                    "port": store.daemon_str("proxy_port"),
                                    "username": store.daemon_str("proxy_username"),
                                    "password": store.daemon_str("proxy_password"),
                                }),
                                ProxyTestSource::System => {
                                    let dto = store.system_proxy().cloned().unwrap_or_default();
                                    json!({
                                        "proxyType": dto.proxy_type,
                                        "host": dto.host,
                                        "port": dto.port.to_string(),
                                        "username": "",
                                        "password": "",
                                    })
                                }
                            };
                            store.call_with(
                                busy_key,
                                method::DAEMON_CONFIG_PROXY_TEST,
                                params,
                                cx,
                                move |store, result, cx| {
                                    let text = match result {
                                        Ok(value) => {
                                            let ms = value
                                                .get("latencyMs")
                                                .and_then(serde_json::Value::as_i64)
                                                .unwrap_or(0)
                                                .to_string();
                                            translator.text_with("proxyTestSuccess", &[("ms", &ms)])
                                        }
                                        Err(error) => translator.text_with(
                                            "proxyTestFailed",
                                            &[("error", &rpc_error_text(&translator, &error))],
                                        ),
                                    };
                                    store.set_transient(result_key, json!(text), cx);
                                },
                            );
                        });
                    }
                }),
            )
    })
}

#[cfg(test)]
mod tests {
    use super::bt_proxy_hint;

    fn manual(proxy_type: &str, host: &str, port: &str) -> Option<&'static str> {
        bt_proxy_hint("manual", proxy_type, host, port)
    }

    #[test]
    fn missing_host_or_port_wins() {
        assert_eq!(manual("socks5", "", "1080"), Some("btProxyNoServer"));
        assert_eq!(manual("https", "proxy.lan", " "), Some("btProxyNoServer"));
    }

    #[test]
    fn https_is_unsupported() {
        assert_eq!(
            manual("https", "proxy.lan", "443"),
            Some("btProxyUnsupportedType")
        );
    }

    #[test]
    fn http_and_socks4_cannot_relay_udp() {
        assert_eq!(manual("http", "proxy.lan", "8080"), Some("btProxyNoUdp"));
        assert_eq!(manual("socks4", "proxy.lan", "1080"), Some("btProxyNoUdp"));
    }

    #[test]
    fn socks5_needs_no_hint() {
        assert_eq!(manual("socks5", "proxy.lan", "1080"), None);
    }

    #[test]
    fn system_source_explains_detection_regardless_of_manual_fields() {
        assert_eq!(
            bt_proxy_hint("system", "https", "", ""),
            Some("btProxySystemNote")
        );
    }
}
