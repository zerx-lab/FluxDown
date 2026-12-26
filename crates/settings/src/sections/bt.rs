//! BitTorrent：主页面（总开关、下载、做种、连接与防吸血入口）与子页停止条件、端口与传输、
//! Tracker 与节点、I2P；防吸血的三个子页见 [`super::bt_guard`]。

use std::collections::HashSet;
use std::rc::Rc;

use fluxdown_protocol::BtPortStatusDto;
use fluxdown_ui_components::{FluxIcon, tooltip_view};
use fluxdown_ui_theme::active_theme;
use gpui::{
    App, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use gpui_component::{h_flex, v_flex};

use super::{
    SectionContext, bt_guard,
    subscription::{self, ListFormat},
};
use crate::store::SettingsStore;
use crate::ui::{
    Control, Getter, NavGroup, NumberText, Setter, SettingsPage, SettingsRow, SettingsSection,
    SettingsTab, UNIT_DROPDOWN_WIDTH, beside_unit, dropdown_button, meta_text, render_number_text,
};

const STOP_TAB: &str = "stop";
/// 「端口与传输」子页；设置视图在它和主页面可见时轮询监听与映射状态
/// （`SettingsView::sync_port_status_poll`）。
pub(crate) const PORT_TAB: &str = "port";
const PEERS_TAB: &str = "peers";
const I2P_TAB: &str = "i2p";

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    let store = ctx.store.read(cx);
    let main = SettingsTab::new("", SharedString::default())
        .sections([
            enable_section(ctx, store),
            download_section(ctx),
            seeding_section(ctx, store),
            connection_section(ctx, store),
            bt_guard::entry_section(ctx, store),
        ])
        .gated(store.daemon_bool("bt_enabled"));
    let page = ctx
        .page("bt", NavGroup::Network, "Bt", FluxIcon::Magnet)
        .tab(main)
        .tab(stop_tab(ctx))
        .tab(port_tab(ctx, store))
        .tab(peers_tab(ctx, store))
        .tab(i2p_tab(ctx, store));
    bt_guard::tabs(ctx, store)
        .into_iter()
        .fold(page, SettingsPage::tab)
}

/// 下拉 / 分段选项：`(wire 值, 文案键)`。
pub(super) fn options(
    ctx: &SectionContext,
    pairs: &[(&'static str, &str)],
) -> Vec<(SharedString, SharedString)> {
    pairs
        .iter()
        .map(|(value, key)| (SharedString::from(*value), ctx.t(key)))
        .collect()
}

// ───────────────────────── 主页面 ─────────────────────────

fn enable_section(ctx: &SectionContext, store: &SettingsStore) -> SettingsSection {
    let port = listen_port(store).to_string();
    SettingsSection::new().row(
        ctx.setting("BtEnabled", ctx.daemon_switch("bt_enabled"))
            .description(ctx.t_with("setBtListeningOn", &[("port", &port)])),
    )
}

/// 实际监听端口；会话未运行或尚无快照时取配置的起始端口。
fn listen_port(store: &SettingsStore) -> i64 {
    match store.bt_port_status() {
        Some(status) if status.running && status.listen_port != 0 => i64::from(status.listen_port),
        _ => store.daemon_i64("bt_port_start"),
    }
}

/// 新建任务的默认选片。热更新，不重建 BT 会话。
fn download_section(ctx: &SectionContext) -> SettingsSection {
    let piece_order = options(
        ctx,
        &[
            ("rarest", "setOptPieceRarest"),
            ("sequential", "setOptPieceSequential"),
        ],
    );
    ctx.section("BtDownload").rows([
        ctx.setting(
            "BtPieceOrder",
            ctx.daemon_dropdown("bt_piece_order", piece_order),
        ),
        ctx.setting(
            "BtFirstLastPiecesFirstDefault",
            ctx.daemon_switch("bt_first_last_pieces_first"),
        ),
        ctx.setting(
            "BtSelectionAutoDefault",
            ctx.daemon_switch("bt_selection_auto_default"),
        ),
    ])
}

fn seeding_section(ctx: &SectionContext, store: &SettingsStore) -> SettingsSection {
    ctx.section("Seeding").row(
        ctx.setting("BtSeedEnabled", ctx.daemon_switch("bt_seed_enabled"))
            .kids(
                store.daemon_bool("bt_seed_enabled"),
                ctx.needs_on("BtSeedEnabled"),
                [
                    ctx.setting("BtAutoReseed", ctx.daemon_switch("bt_auto_reseed")),
                    ctx.setting("BtSeedMaxActive", ctx.daemon_number("bt_seed_max_active")),
                    ctx.subpage("bt", STOP_TAB, "BtStop", stop_summary(ctx, store)),
                ],
            ),
    )
}

/// 停止条件摘要：只列出已启用（非 0）的条件，按组合方式连接。
fn stop_summary(ctx: &SectionContext, store: &SettingsStore) -> SharedString {
    let mut parts: Vec<String> = Vec::new();
    for (key, label) in [
        ("bt_seed_ratio_limit", "setStopRatio"),
        ("bt_seed_post_ratio_limit", "setStopPostRatio"),
    ] {
        let ratio = store.daemon_f64(key);
        if ratio > 0.0 {
            // `{:?}` 让整数倍率保留一位小数（`2.0`）。
            parts.push(
                ctx.t_with(label, &[("n", &format!("{ratio:?}"))])
                    .to_string(),
            );
        }
    }
    let minutes = store.daemon_i64("bt_seed_time_limit_minutes");
    if minutes > 0 {
        parts.push(duration_text(
            ctx,
            minutes,
            &store.daemon_str("bt_seed_time_limit_unit"),
        ));
    }
    let inactive = store.daemon_i64("bt_seed_inactive_time_limit_minutes");
    if inactive > 0 {
        let time = duration_text(
            ctx,
            inactive,
            &store.daemon_str("bt_seed_inactive_time_limit_unit"),
        );
        parts.push(ctx.t_with("setStopInactive", &[("n", &time)]).to_string());
    }
    if parts.is_empty() {
        return ctx.t("setStopNever");
    }
    let joiner = ctx.t(if store.daemon_str("bt_seed_limit_operator") == "and" {
        "setStopAnd"
    } else {
        "setStopOr"
    });
    let joiner: &str = &joiner;
    SharedString::from(parts.join(joiner))
}

fn duration_text(ctx: &SectionContext, value: i64, unit: &str) -> String {
    let unit = match unit {
        "hours" => "timeUnitHours",
        "days" => "timeUnitDays",
        _ => "timeUnitMinutes",
    };
    format!("{value} {}", ctx.t(unit))
}

fn connection_section(ctx: &SectionContext, store: &SettingsStore) -> SettingsSection {
    ctx.section("Connection").rows([
        ctx.subpage("bt", PORT_TAB, "BtPort", port_summary(ctx, store)),
        ctx.subpage(
            "bt",
            PEERS_TAB,
            "BtPeers",
            ctx.t_count("setValueTrackers", tracker_count(store)),
        ),
        ctx.subpage(
            "bt",
            I2P_TAB,
            "BtI2p",
            ctx.on_off(store.daemon_bool("bt_i2p_enabled")),
        ),
    ])
}

/// 「端口与传输」入口：监听端口 + 端口映射结果。
fn port_summary(ctx: &SectionContext, store: &SettingsStore) -> SharedString {
    let port = listen_port(store);
    let mapping = store
        .bt_port_status()
        .filter(|status| status.running && store.daemon_bool("bt_enable_upnp"))
        .and_then(mapping_summary_key);
    SharedString::from(match mapping {
        Some(key) => format!("{port} · {}", ctx.t(key)),
        None => port.to_string(),
    })
}

/// 全部映射的汇总状态文案键：任一失败按失败，任一进行中按进行中，全部成功才算已映射。
fn mapping_summary_key(status: &BtPortStatusDto) -> Option<&'static str> {
    let any = |state: &str| status.mappings.iter().any(|m| m.state == state);
    if any("failed") {
        Some("btPortMappingFailed")
    } else if any("pending") {
        Some("btPortMappingPending")
    } else if !status.mappings.is_empty() && status.mappings.iter().all(|m| m.state == "mapped") {
        Some("setValueMapped")
    } else {
        None
    }
}

/// 生效的 Tracker 数：手填列表与订阅缓存（订阅开启时）去重后的非注释行。
fn tracker_count(store: &SettingsStore) -> usize {
    let custom = store.daemon_str("bt_custom_trackers");
    let subscribed = if store.daemon_bool("bt_tracker_sub_enabled") {
        store.daemon_str("bt_tracker_sub_cache")
    } else {
        String::new()
    };
    ListFormat::Lines
        .entries(&custom)
        .chain(ListFormat::Lines.entries(&subscribed))
        .filter(|entry| !entry.starts_with('#'))
        .collect::<HashSet<_>>()
        .len()
}

// ───────────────────────── 停止条件 ─────────────────────────

fn stop_tab(ctx: &SectionContext) -> SettingsTab {
    let get = ctx.store();
    let set = ctx.store();
    let operator = Control::segmented(
        options(ctx, &[("or", "setOptMatchAny"), ("and", "setOptMatchAll")]),
        move |cx: &App| SharedString::from(get.read(cx).daemon_str("bt_seed_limit_operator")),
        move |value: SharedString, cx: &mut App| {
            set.update(cx, |store, cx| {
                store.set_daemon("bt_seed_limit_operator", value.to_string(), cx);
            });
        },
    );
    let ratio = |name: &str, key: &'static str| {
        ctx.setting(
            name,
            ctx.daemon_number_with(key, 0.1)
                .unit(ctx.t("btSeedRatioUnit"))
                .zero(ctx.t("setValueUnlimited")),
        )
    };
    let then_action = options(
        ctx,
        &[
            ("stop", "setOptKeepTask"),
            ("delete", "btSeedDeleteTask"),
            ("delete_files", "btSeedDeleteTaskAndFiles"),
        ],
    );
    ctx.subtab(STOP_TAB, "BtStop").sections([
        SettingsSection::new().rows([
            ctx.setting(
                "BtSeedConditionsOperator",
                ctx.synced("bt_seed_limit_operator", operator),
            ),
            ratio("BtSeedRatioLimit", "bt_seed_ratio_limit"),
            ratio("BtSeedPostRatioLimit", "bt_seed_post_ratio_limit"),
            ctx.setting(
                "BtSeedTimeLimit",
                duration_control(ctx, "bt_seed_time_limit_minutes", "bt_seed_time_limit_unit"),
            ),
            ctx.setting(
                "BtSeedInactiveTimeLimit",
                duration_control(
                    ctx,
                    "bt_seed_inactive_time_limit_minutes",
                    "bt_seed_inactive_time_limit_unit",
                ),
            ),
        ]),
        SettingsSection::new().row(ctx.setting(
            "BtSeedThenAction",
            ctx.daemon_dropdown("bt_seed_then_action", then_action),
        )),
    ])
}

/// 时长限制：数字 + 单位下拉并排（0 = 不限）。数字按所选单位解读，两者合占分组控件宽度。
fn duration_control(
    ctx: &SectionContext,
    value_key: &'static str,
    unit_key: &'static str,
) -> Control {
    let zero = ctx.t("setValueUnlimited");
    let store = ctx.store();
    let units = options(
        ctx,
        &[
            ("minutes", "timeUnitMinutes"),
            ("hours", "timeUnitHours"),
            ("days", "timeUnitDays"),
        ],
    );
    Control::field(
        move |disabled, row_key, width, window: &mut Window, cx: &mut App| {
            let gap = active_theme(cx).tokens().spacing.xs;
            let get_store = store.clone();
            let set_store = store.clone();
            let get: Getter<f64> =
                Rc::new(move |cx: &App| get_store.read(cx).daemon_i64(value_key) as f64);
            let set: Setter<f64> = Rc::new(move |value: f64, cx: &mut App| {
                set_store.update(cx, |store, cx| {
                    store.set_daemon_i64(value_key, value.round() as i64, cx);
                });
            });
            let number_width = beside_unit(width, cx);
            let number = render_number_text(
                0.0,
                f64::from(i32::MAX),
                1.0,
                &get,
                &set,
                disabled,
                &SharedString::from(format!("{row_key}-{value_key}")),
                number_width,
                NumberText {
                    unit: None,
                    zero: Some(zero.clone()),
                },
                window,
                cx,
            );
            let unit_store = store.clone();
            let dropdown = dropdown_button(
                format!("{row_key}-unit"),
                &units,
                SharedString::from(store.read(cx).daemon_str(unit_key)),
                disabled,
                None,
                Rc::new(move |value: SharedString, cx: &mut App| {
                    unit_store.update(cx, |store, cx| {
                        store.set_daemon(unit_key, value.to_string(), cx);
                    });
                }),
                cx,
            );
            h_flex().gap(gap).items_center().child(number).child(
                div()
                    .w(active_theme(cx).text_extent(UNIT_DROPDOWN_WIDTH))
                    .child(dropdown),
            )
        },
    )
}

// ───────────────────────── 端口与传输 ─────────────────────────

fn port_tab(ctx: &SectionContext, store: &SettingsStore) -> SettingsTab {
    let mse = options(
        ctx,
        &[
            ("disabled", "setOptMseOff"),
            ("enabled", "setOptMsePrefer"),
            ("forced", "setOptMseRequire"),
        ],
    );
    ctx.subtab(PORT_TAB, "BtPort").sections([
        ctx.section("Port").rows([
            ctx.setting("BtListenPortStart", ctx.daemon_number("bt_port_start")),
            ctx.setting("BtListenPortEnd", ctx.daemon_number("bt_port_end")),
            listener_row(ctx, store),
            ctx.setting("BtEnableUpnp", ctx.daemon_switch("bt_enable_upnp"))
                .kids(
                    store.daemon_bool("bt_enable_upnp"),
                    ctx.needs_on("BtEnableUpnp"),
                    [mapping_row(ctx, store)],
                ),
        ]),
        ctx.section("Transport").rows([
            ctx.setting("BtMseMode", ctx.daemon_dropdown("bt_mse_mode", mse)),
            ctx.setting("BtEnableUtp", ctx.daemon_switch("bt_enable_utp"))
                .kids(
                    store.daemon_bool("bt_enable_utp"),
                    ctx.needs_on("BtEnableUtp"),
                    [ctx.setting(
                        "BtUtpCongestion",
                        ctx.daemon_enum_dropdown("bt_utp_congestion", "btUtpCongestion"),
                    )],
                ),
        ]),
        ctx.section("Connections").rows([
            ctx.setting("BtMaxConnections", ctx.daemon_number("bt_max_connections")),
            ctx.setting(
                "BtMaxConnectionsPerTorrent",
                ctx.daemon_number("bt_max_connections_per_torrent"),
            ),
            ctx.setting("BtUploadSlots", ctx.daemon_number("bt_upload_slots")),
        ]),
    ])
}

fn listener_row(ctx: &SectionContext, store: &SettingsStore) -> SettingsRow {
    let listener = match store.bt_port_status() {
        None => ctx.t("btListenerUnavailable"),
        Some(status) if !status.running => ctx.t("btListenerIdle"),
        Some(status) if status.listen_port == 0 => ctx.t("btListenerNoPort"),
        Some(status) => ctx.t_with(
            "btListenerActive",
            &[("port", &status.listen_port.to_string())],
        ),
    };
    ctx.setting(
        "BtListenerStatus",
        Control::custom(move |_, _, _, cx: &mut App| meta_text(cx).child(listener.clone())),
    )
    .description(ctx.t("btReachabilityUnverified"))
}

/// 单段状态文字的最大宽度（100% 字号基准）；超出截断，失败原因悬停看全文。
const PORT_SEGMENT_MAX_WIDTH: f32 = 320.;

/// 映射状态行：外网地址作说明，各端口的映射结果靠右逐段列出。
fn mapping_row(ctx: &SectionContext, store: &SettingsStore) -> SettingsRow {
    let mut external_ip = None;
    let mut chips: Vec<(SharedString, Option<SharedString>)> = Vec::new();
    // 尚无快照（首轮在途 / 旧 daemon 无此方法）时行内留空。
    for segment in store
        .bt_port_status()
        .map(port_mapping_segments)
        .unwrap_or_default()
    {
        let text = port_segment_text(ctx, &segment);
        if matches!(segment, PortSegment::ExternalIp(_)) {
            external_ip = Some(text.0);
        } else {
            chips.push(text);
        }
    }
    let row = ctx.setting(
        "BtPortMappingStatus",
        Control::custom(move |_, row_key, _, cx: &mut App| {
            let theme = active_theme(cx);
            let gap = theme.tokens().spacing.xxs;
            let max_w = theme.text_extent(PORT_SEGMENT_MAX_WIDTH);
            v_flex()
                .min_w_0()
                .items_end()
                .gap(gap)
                .children(chips.iter().enumerate().map(|(index, (text, full))| {
                    let label = meta_text(cx).truncate().child(text.clone());
                    let chip = div()
                        .id(SharedString::from(format!("{row_key}-segment-{index}")))
                        .min_w_0()
                        .max_w(max_w);
                    match full {
                        Some(full) => {
                            let full = full.clone();
                            chip.tooltip(move |window, cx| tooltip_view(full.clone(), window, cx))
                                .child(label)
                        }
                        None => chip.child(label),
                    }
                }))
        }),
    );
    match external_ip {
        Some(ip) => row.description(ip),
        None => row,
    }
}

/// 端口映射状态的一段（纯数据，文案在渲染时按语言查表）。
#[derive(Clone, Debug, PartialEq, Eq)]
enum PortSegment {
    /// BT 会话未运行：尚未请求映射。
    Idle,
    Mapping {
        /// `TCP 6881` / `UDP 6881 → 50123`。
        port: String,
        state: PortSegmentState,
    },
    ExternalIp(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PortSegmentState {
    /// 附显示用方法名（`UPnP` / `NAT-PMP` / `PCP`，未知取原值）。
    Mapped(String),
    Pending,
    Failed(String),
    /// 未识别的 wire 状态，原样显示。
    Other(String),
}

/// `daemon.bt.portStatus` → 状态各段：未运行一段「空闲」；否则每个映射一段，
/// 任一映射带外网地址时末尾追加一段（取第一个非空地址）。
fn port_mapping_segments(status: &BtPortStatusDto) -> Vec<PortSegment> {
    if !status.running {
        return vec![PortSegment::Idle];
    }
    let mut segments: Vec<PortSegment> = status
        .mappings
        .iter()
        .map(|mapping| {
            let mut port = format!(
                "{} {}",
                mapping.protocol.to_uppercase(),
                mapping.internal_port
            );
            if mapping.state == "mapped"
                && mapping.external_port != 0
                && mapping.external_port != mapping.internal_port
            {
                port.push_str(&format!(" → {}", mapping.external_port));
            }
            let state = match mapping.state.as_str() {
                "mapped" => PortSegmentState::Mapped(method_label(&mapping.method)),
                "pending" => PortSegmentState::Pending,
                "failed" => PortSegmentState::Failed(mapping.message.trim().to_owned()),
                other => PortSegmentState::Other(other.to_owned()),
            };
            PortSegment::Mapping { port, state }
        })
        .collect();
    if let Some(ip) = status
        .mappings
        .iter()
        .map(|mapping| mapping.external_ip.trim())
        .find(|ip| !ip.is_empty())
    {
        segments.push(PortSegment::ExternalIp(ip.to_owned()));
    }
    segments
}

/// wire 方法名 → 显示名；未知值原样返回。
fn method_label(method: &str) -> String {
    match method {
        "upnp" => "UPnP".to_owned(),
        "natPmp" => "NAT-PMP".to_owned(),
        "pcp" => "PCP".to_owned(),
        other => other.to_owned(),
    }
}

/// 一段的显示文字 + 悬停全文（仅失败原因可能被截断，带全文）。失败原因压成单行。
fn port_segment_text(
    ctx: &SectionContext,
    segment: &PortSegment,
) -> (SharedString, Option<SharedString>) {
    match segment {
        PortSegment::Idle => (ctx.t("btPortMappingIdle"), None),
        PortSegment::ExternalIp(ip) => (ctx.t_with("btPortMappingExternalIp", &[("ip", ip)]), None),
        PortSegment::Mapping { port, state } => {
            let (status, full) = match state {
                PortSegmentState::Mapped(method) => (
                    ctx.translator
                        .text_with("btPortMappingMapped", &[("method", method)]),
                    None,
                ),
                PortSegmentState::Pending => (ctx.t("btPortMappingPending").to_string(), None),
                PortSegmentState::Failed(message) => {
                    let failed = ctx.t("btPortMappingFailed").to_string();
                    if message.is_empty() {
                        (failed, None)
                    } else {
                        let line = message.split_whitespace().collect::<Vec<_>>().join(" ");
                        let full = format!("{port} {failed}: {message}");
                        (format!("{failed}: {line}"), Some(full))
                    }
                }
                PortSegmentState::Other(raw) => (raw.clone(), None),
            };
            (
                SharedString::from(format!("{port} {status}")),
                full.map(SharedString::from),
            )
        }
    }
}

// ───────────────────────── Tracker 与节点 · I2P ─────────────────────────

fn peers_tab(ctx: &SectionContext, store: &SettingsStore) -> SettingsTab {
    ctx.subtab(PEERS_TAB, "BtPeers").sections([
        ctx.section("Tracker").rows([
            subscription::list_item(
                ctx,
                "BtTrackerList",
                "btTrackerPlaceholder",
                "bt_custom_trackers",
                ListFormat::Lines,
            ),
            ctx.setting("BtTrackerSub", ctx.daemon_switch("bt_tracker_sub_enabled"))
                .kids(
                    store.daemon_bool("bt_tracker_sub_enabled"),
                    ctx.needs_on("BtTrackerSub"),
                    [
                        subscription::list_item(
                            ctx,
                            "BtTrackerSubUrls",
                            "btTrackerSubPlaceholder",
                            "bt_tracker_sub_urls",
                            ListFormat::Lines,
                        ),
                        subscription::status_item(ctx, subscription::SubscriptionKind::BtTrackers),
                    ],
                ),
            ctx.setting(
                "BtAnnounceAllTiers",
                ctx.daemon_switch("bt_announce_all_tiers"),
            ),
            ctx.setting(
                "BtAnnounceAllTrackers",
                ctx.daemon_switch("bt_announce_all_trackers"),
            ),
        ]),
        ctx.section("FindPeers").rows([
            ctx.setting("BtEnableDht", ctx.daemon_switch("bt_enable_dht")),
            ctx.setting("BtEnableLsd", ctx.daemon_switch("bt_enable_lsd")),
            ctx.setting("BtEnableWebseed", ctx.daemon_switch("bt_enable_webseed")),
        ]),
    ])
}

fn i2p_tab(ctx: &SectionContext, store: &SettingsStore) -> SettingsTab {
    ctx.subtab(I2P_TAB, "BtI2p").section(
        SettingsSection::new().row(
            ctx.setting("BtI2pEnabled", ctx.daemon_switch("bt_i2p_enabled"))
                .kids(
                    store.daemon_bool("bt_i2p_enabled"),
                    ctx.needs_on("BtI2pEnabled"),
                    [
                        ctx.setting("BtI2pSamHost", ctx.daemon_input("bt_i2p_sam_host")),
                        ctx.setting("BtI2pSamPort", ctx.daemon_number("bt_i2p_sam_port")),
                        ctx.setting("BtI2pMixed", ctx.daemon_switch("bt_i2p_mixed")),
                    ],
                ),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::{PortSegment, PortSegmentState, port_mapping_segments};
    use fluxdown_protocol::{BtPortMappingDto, BtPortStatusDto};

    fn mapping(
        protocol: &str,
        internal: u32,
        external: u32,
        method: &str,
        state: &str,
    ) -> BtPortMappingDto {
        BtPortMappingDto {
            protocol: protocol.to_owned(),
            internal_port: internal,
            external_port: external,
            method: method.to_owned(),
            external_ip: String::new(),
            state: state.to_owned(),
            message: String::new(),
        }
    }

    fn running(mappings: Vec<BtPortMappingDto>) -> BtPortStatusDto {
        BtPortStatusDto {
            running: true,
            listen_port: 6881,
            mappings,
        }
    }

    fn segment(port: &str, state: PortSegmentState) -> PortSegment {
        PortSegment::Mapping {
            port: port.to_owned(),
            state,
        }
    }

    #[test]
    fn not_running_is_idle() {
        let status = BtPortStatusDto {
            running: false,
            listen_port: 0,
            mappings: vec![mapping("tcp", 6881, 6881, "upnp", "mapped")],
        };
        assert_eq!(port_mapping_segments(&status), vec![PortSegment::Idle]);
    }

    #[test]
    fn mapped_same_port_shows_single_port() {
        let status = running(vec![mapping("tcp", 6881, 6881, "upnp", "mapped")]);
        assert_eq!(
            port_mapping_segments(&status),
            vec![segment(
                "TCP 6881",
                PortSegmentState::Mapped("UPnP".to_owned())
            )]
        );
    }

    #[test]
    fn mapped_different_external_port_shows_arrow() {
        let status = running(vec![
            mapping("udp", 6881, 50123, "natPmp", "mapped"),
            mapping("tcp", 6881, 0, "pcp", "mapped"),
        ]);
        assert_eq!(
            port_mapping_segments(&status),
            vec![
                segment(
                    "UDP 6881 → 50123",
                    PortSegmentState::Mapped("NAT-PMP".to_owned())
                ),
                segment("TCP 6881", PortSegmentState::Mapped("PCP".to_owned())),
            ]
        );
    }

    #[test]
    fn pending_mapping() {
        let status = running(vec![mapping("tcp", 6881, 0, "", "pending")]);
        assert_eq!(
            port_mapping_segments(&status),
            vec![segment("TCP 6881", PortSegmentState::Pending)]
        );
    }

    #[test]
    fn failed_mapping_keeps_message() {
        let mut failed = mapping("udp", 6881, 0, "", "failed");
        failed.message = "  router refused\nconflict  ".to_owned();
        assert_eq!(
            port_mapping_segments(&running(vec![failed])),
            vec![segment(
                "UDP 6881",
                PortSegmentState::Failed("router refused\nconflict".to_owned())
            )]
        );
    }

    #[test]
    fn external_ip_appended_once_at_end() {
        let mut tcp = mapping("tcp", 6881, 6881, "upnp", "mapped");
        tcp.external_ip = "203.0.113.7".to_owned();
        let mut udp = mapping("udp", 6881, 6881, "upnp", "mapped");
        udp.external_ip = "203.0.113.7".to_owned();
        let segments = port_mapping_segments(&running(vec![tcp, udp]));
        assert_eq!(segments.len(), 3);
        assert_eq!(
            segments.last(),
            Some(&PortSegment::ExternalIp("203.0.113.7".to_owned()))
        );
    }

    #[test]
    fn running_without_mappings_is_empty() {
        assert!(port_mapping_segments(&running(Vec::new())).is_empty());
    }

    #[test]
    fn unknown_method_and_state_shown_raw() {
        let status = running(vec![
            mapping("tcp", 6881, 6881, "igdv3", "mapped"),
            mapping("udp", 6881, 0, "", "renewing"),
        ]);
        assert_eq!(
            port_mapping_segments(&status),
            vec![
                segment("TCP 6881", PortSegmentState::Mapped("igdv3".to_owned())),
                segment("UDP 6881", PortSegmentState::Other("renewing".to_owned())),
            ]
        );
    }
}
