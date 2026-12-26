// 配置同步里 BT、防吸血与 eD2K 的同步项。商店版不引入这里，那些项在商店版不显示，也不会被改动。
import { t } from "../../i18n";
import type { MessageKey } from "../../i18n";
import { registerSyncGroup } from "../sync/labels";

const inPart = (part: MessageKey, name: MessageKey) => () => t("appSyncP2pItem", { part: t(part), name: t(name) });

export function register(): void {
  registerSyncGroup({
    id: "bt",
    title: "syncScopeBt",
    icon: "share-2",
    labels: {
      "bt.enabled": "btEnabled",
      "bt.enable_dht": "btEnableDht",
      "bt.enable_upnp": "btEnableUpnp",
      "bt.enable_utp": "btEnableUtp",
      "bt.enable_lsd": "btEnableLsd",
      "bt.enable_webseed": "btEnableWebseed",
      "bt.custom_trackers": "btTrackerList",
      "bt.piece_order": "btPieceOrder",
      "bt.first_last_pieces_first": "btFirstLastPiecesFirst",
      "bt.selection_auto_default": "btSelectionAutoDefault",
      "bt.announce_all_tiers": "btAnnounceAllTiers",
      "bt.announce_all_trackers": "btAnnounceAllTrackers",
      "bt.tracker_sub_enabled": "btTrackerSub",
      "bt.tracker_sub_urls": inPart("btTrackerSub", "btTrackerSubUrls"),
      "bt.seed_enabled": "btSeedEnabled",
      "bt.auto_reseed": "btAutoReseed",
      "bt.seed_ratio_limit": "appSyncSeedRatio",
      "bt.seed_post_ratio_limit": "appSyncSeedPostRatio",
      "bt.seed_time_limit_minutes": "appSyncSeedTime",
      "bt.seed_time_limit_unit": "btSeedTimeLimitUnit",
      "bt.seed_inactive_time_limit_minutes": "appSyncSeedInactiveTime",
      "bt.seed_inactive_time_limit_unit": "btSeedInactiveTimeLimitUnit",
      "bt.seed_limit_operator": "appSyncSeedOperator",
      "bt.seed_then_action": "appSyncSeedThen",
      "bt.seed_max_active": "btSeedMaxActive",
      "bt.mse_mode": "btMseMode",
      "bt.utp_congestion": "btUtpCongestion",
      "bt.upload_slots": "btUploadSlots",
      "bt.max_connections": "btMaxConnections",
      "bt.max_connections_per_torrent": "btMaxConnectionsPerTorrent",
      "bt.proxy_enabled": "btProxyEnabled",
      "bt.proxy_peers": inPart("btProxyEnabled", "btProxyPeers"),
      "bt.proxy_source": inPart("btProxyEnabled", "btProxySource"),
      "bt.i2p_enabled": "btI2pEnabled",
      "bt.i2p_mixed": inPart("btI2pEnabled", "btI2pMixed"),
    },
  });
  registerSyncGroup({
    id: "btGuard",
    title: "syncScopeBtGuard",
    icon: "shield",
    labels: {
      "bt.guard.enabled": "btGuardEnabled",
      "bt.guard.rule_excessive": "btGuardRuleExcessive",
      "bt.guard.rule_rerequest": "btGuardRuleRerequest",
      "bt.guard.rule_rewind": "btGuardRuleRewind",
      "bt.guard.rule_lag": "btGuardRuleLag",
      "bt.guard.rule_fingerprint": "btGuardRuleFingerprint",
      "bt.guard.cloud_enabled": "btGuardCloudEnabled",
      "bt.guard.cloud_mode": "btGuardCloudMode",
      "bt.guard.excess_ratio_pct": "btGuardExcessRatio",
      "bt.guard.min_torrent_mib": "btGuardMinTorrent",
      "bt.guard.rewind_tolerance_pct": "btGuardRewindTolerance",
      "bt.guard.throttle_kib": "btGuardThrottleKib",
      "bt.guard.ban_base_hours": "btGuardBanBaseHours",
      "bt.guard.ban_max_days": "btGuardBanMaxDays",
      "bt.guard.downloading_max_action": "btGuardDownloadingMaxAction",
      "bt.guard.skip_private": "btGuardSkipPrivate",
      "bt.guard.skip_lan": "btGuardSkipLan",
      "bt.guard.ipv6_prefix": "btGuardIpv6Prefix",
      "bt.guard.filter_urls": "btGuardFilterUrls",
      "bt.guard.client_rules": "btGuardClientRules",
    },
  });
  registerSyncGroup({
    id: "ed2k",
    title: "syncScopeEd2k",
    icon: "network",
    labels: {
      "ed2k.enable_kad": "ed2kEnableKad",
      "ed2k.enable_upnp": "ed2kEnableUpnp",
      "ed2k.server_list": "ed2kServerList",
      "ed2k.server_sub_enabled": "ed2kServerSub",
      "ed2k.server_sub_urls": inPart("ed2kServerSub", "ed2kServerSubUrls"),
    },
  });
  // 公共页面已登记下载与代理两组，这里只补上属于 BT / eD2K 的项。
  registerSyncGroup({
    id: "download",
    title: "syncScopeDownload",
    icon: "download",
    labels: { "download.upload_limit_bytes": "uploadLimit" },
  });
  registerSyncGroup({
    id: "proxy",
    title: "syncScopeProxy",
    icon: "globe",
    note: "appSyncProxyNote",
    labels: {
      "proxy.protocol_bt": "proxyProtocolBt",
      "proxy.protocol_ed2k": "proxyProtocolEd2k",
    },
  });
}
