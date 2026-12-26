//! eD2K：主页面（查找文件：服务器入口、Kad 网络与节点入口；连接：端口、UPnP、HighID 检测）与
//! 子页「服务器」（列表 + server.met 订阅）、「Kad 节点」（nodes.dat 订阅 + 引导）。
//! 检测与引导面板见 [`super::ed2k_probe`]。

use std::collections::HashSet;

use fluxdown_ui_components::FluxIcon;
use gpui::{App, SharedString};

use super::{
    SectionContext,
    ed2k_probe::{bootstrap_item, id_check_item},
    subscription::{self, ListFormat},
};
use crate::store::SettingsStore;
use crate::ui::{NavGroup, SettingsPage, SettingsSection, SettingsTab};

const SERVERS_TAB: &str = "servers";
const NODES_TAB: &str = "nodes";

pub(crate) fn page(ctx: &SectionContext, cx: &mut App) -> SettingsPage {
    let store = ctx.store.read(cx);
    ctx.page("ed2k", NavGroup::Network, "Ed2k", FluxIcon::Link)
        .sections([find_section(ctx, store), connection_section(ctx)])
        .tab(servers_tab(ctx, store))
        .tab(nodes_tab(ctx, store))
}

fn find_section(ctx: &SectionContext, store: &SettingsStore) -> SettingsSection {
    let node_sources = ListFormat::Lines
        .entries(&store.daemon_str("ed2k_nodes_dat_url"))
        .filter(|line| !line.starts_with('#'))
        .count();
    ctx.section("FindFiles").rows([
        ctx.subpage(
            "ed2k",
            SERVERS_TAB,
            "Ed2kServers",
            servers_summary(ctx, store),
        ),
        ctx.setting("Ed2kEnableKad", ctx.daemon_switch("ed2k_enable_kad"))
            .kids(
                store.daemon_bool("ed2k_enable_kad"),
                ctx.needs_on("Ed2kEnableKad"),
                [ctx.subpage(
                    "ed2k",
                    NODES_TAB,
                    "Ed2kNodes",
                    ctx.t_count("setValueSubscriptions", node_sources),
                )],
            ),
    ])
}

/// 「服务器」入口：手填与订阅缓存去重后的服务器数，订阅开启时注明。
fn servers_summary(ctx: &SectionContext, store: &SettingsStore) -> SharedString {
    let subscribed = store.daemon_bool("ed2k_server_sub_enabled");
    let custom = store.daemon_str("ed2k_server_list");
    let cached = if subscribed {
        store.daemon_str("ed2k_server_sub_cache")
    } else {
        String::new()
    };
    let count = ListFormat::Comma
        .entries(&custom)
        .chain(ListFormat::Comma.entries(&cached))
        .collect::<HashSet<_>>()
        .len();
    let count = ctx.t_count("setValueServers", count);
    if subscribed {
        SharedString::from(format!("{count} · {}", ctx.t("setValueSubscribed")))
    } else {
        count
    }
}

fn connection_section(ctx: &SectionContext) -> SettingsSection {
    ctx.section("Connection").rows([
        ctx.setting("Ed2kListenPort", ctx.daemon_number("ed2k_listen_port")),
        ctx.setting("Ed2kEnableUpnp", ctx.daemon_switch("ed2k_enable_upnp")),
        id_check_item(ctx),
    ])
}

fn servers_tab(ctx: &SectionContext, store: &SettingsStore) -> SettingsTab {
    ctx.subtab(SERVERS_TAB, "Ed2kServers").section(
        SettingsSection::new().rows([
            subscription::list_item(
                ctx,
                "Ed2kServerList",
                "ed2kServerPlaceholder",
                "ed2k_server_list",
                ListFormat::Comma,
            ),
            ctx.setting(
                "Ed2kServerSub",
                ctx.daemon_switch("ed2k_server_sub_enabled"),
            )
            .kids(
                store.daemon_bool("ed2k_server_sub_enabled"),
                ctx.needs_on("Ed2kServerSub"),
                [
                    subscription::list_item(
                        ctx,
                        "Ed2kServerSubUrls",
                        "ed2kServerSubPlaceholder",
                        "ed2k_server_sub_urls",
                        ListFormat::Lines,
                    ),
                    subscription::status_item(ctx, subscription::SubscriptionKind::Ed2kServers),
                ],
            ),
        ]),
    )
}

fn nodes_tab(ctx: &SectionContext, store: &SettingsStore) -> SettingsTab {
    let kad_enabled = store.daemon_bool("ed2k_enable_kad");
    let mut urls = subscription::list_item(
        ctx,
        "Ed2kNodesSubUrls",
        "ed2kNodesSubPlaceholder",
        "ed2k_nodes_dat_url",
        ListFormat::Lines,
    );
    if !kad_enabled {
        // 停用时在说明位置写原因。
        urls = urls
            .disabled(true)
            .description(ctx.needs_on("Ed2kEnableKad"));
    }
    ctx.subtab(NODES_TAB, "Ed2kNodes")
        .section(SettingsSection::new().rows([
            urls,
            subscription::status_item(ctx, subscription::SubscriptionKind::Ed2kNodes),
            bootstrap_item(ctx, kad_enabled).disabled(!kad_enabled),
        ]))
}
