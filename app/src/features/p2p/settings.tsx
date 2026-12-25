// BT、防吸血、做种、Tracker 与 eD2K 的设置页。
import { t } from "../../i18n";
import { HostScoped, registerRoute, registerSettingsPage, registerSheet, type SettingsKeyword } from "../../shell";
import type { NoParams } from "../../shell/routes";
import { settings } from "../../store";
import { AddEntrySheet } from "./settings/AddEntrySheet";
import { BtPage } from "./settings/BtPage";
import { ClientRuleSheet } from "./settings/ClientRuleSheet";
import { ClientRulesPage } from "./settings/ClientRulesPage";
import { Ed2kPage } from "./settings/Ed2kPage";
import { GuardBansPage } from "./settings/GuardBansPage";
import { GuardEventsPage } from "./settings/GuardEventsPage";
import { GuardPage } from "./settings/GuardPage";
import { type ListName, ListPage } from "./settings/lists";

declare module "../../shell/routes" {
  interface Routes {
    /** 编辑一份清单，如 Tracker 或服务器。 */
    p2pList: { list: ListName };
    guardBans: NoParams;
    guardEvents: NoParams;
    guardClientRules: NoParams;
  }
  interface Sheets {
    guardAddEntry: NoParams;
    /** 编辑一条客户端规则；null 为新增。 */
    guardClientRule: { ruleId: string | null };
  }
}

const onOff = (key: string): string => (settings.flag(key) ? t("appBtOn") : t("btGuardModeOff"));

/** 决定其他条目是否显示的开关。 */
interface Gate {
  key: string;
  title: () => string;
}

const BT: Gate = { key: "bt_enabled", title: () => t("btEnabled") };
const TRACKER_SUB: Gate = { key: "bt_tracker_sub_enabled", title: () => t("btTrackerSub") };
const SEED: Gate = { key: "bt_seed_enabled", title: () => t("btSeedEnabled") };
const PROXY: Gate = { key: "bt_proxy_enabled", title: () => t("btProxyEnabled") };
const UTP: Gate = { key: "bt_enable_utp", title: () => t("btEnableUtp") };
const I2P: Gate = { key: "bt_i2p_enabled", title: () => t("btI2pEnabled") };
const GUARD: Gate = { key: "bt_guard_enabled", title: () => t("btGuardEnabled") };
const CLOUD: Gate = { key: "bt_guard_cloud_enabled", title: () => t("btGuardCloudEnabled") };
const SERVER_SUB: Gate = { key: "ed2k_server_sub_enabled", title: () => t("ed2kServerSub") };
const KAD: Gate = { key: "ed2k_enable_kad", title: () => t("ed2kEnableKad") };

/** 一个条目的搜索词。所依赖的开关（由外到内）没有打开时，指向那个开关并写明要先打开它。 */
function item(text: string, focus: string, ...gates: readonly Gate[]): SettingsKeyword {
  const closed = gates.find(({ key }) => !settings.flag(key));
  return closed === undefined ? { text, focus } : { text, focus: closed.key, note: t("appHostSetTurnOnFirst", { name: closed.title() }) };
}

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerSettingsPage({
    id: "bt",
    scope: "host",
    group: "protocol",
    order: 10,
    title: () => t("settingsCatBt"),
    icon: "magnet",
    value: () => onOff("bt_enabled"),
    keywords: () => [
      item(t("btEnabled"), "bt_enabled"),
      item(t("btTrackerList"), "bt_custom_trackers", BT),
      item(t("btTrackerSub"), "bt_tracker_sub_enabled", BT),
      item(t("btTrackerSubUrls"), "bt_tracker_sub_urls", BT, TRACKER_SUB),
      item(t("uploadLimit"), "upload_limit_bytes", BT),
      item(t("btSeedEnabled"), "bt_seed_enabled", BT),
      item(t("btAutoReseed"), "bt_auto_reseed", BT, SEED),
      item(t("btSeedMaxActive"), "bt_seed_max_active", BT, SEED),
      item(t("btSeedRatioLimit"), "bt_seed_ratio_limit", BT, SEED),
      item(t("btSeedPostRatioLimit"), "bt_seed_post_ratio_limit", BT, SEED),
      item(t("btSeedTimeLimit"), "bt_seed_time_limit_minutes", BT, SEED),
      item(t("btSeedInactiveTimeLimit"), "bt_seed_inactive_time_limit_minutes", BT, SEED),
      item(t("btSeedConditionsOperator"), "bt_seed_limit_operator", BT, SEED),
      item(t("btSeedThenAction"), "bt_seed_then_action", BT, SEED),
      item(t("btPieceOrder"), "bt_piece_order", BT),
      item(t("btFirstLastPiecesFirstDefault"), "bt_first_last_pieces_first", BT),
      item(t("btSelectionAutoDefault"), "bt_selection_auto_default", BT),
      item(t("btListenPortStart"), "bt_port_start", BT),
      item(t("btListenPortEnd"), "bt_port_end", BT),
      item(t("btEnableUpnp"), "bt_enable_upnp", BT),
      item(t("btEnableDht"), "bt_enable_dht", BT),
      item(t("btEnableLsd"), "bt_enable_lsd", BT),
      item(t("btEnableWebseed"), "bt_enable_webseed", BT),
      item(t("btMaxConnections"), "bt_max_connections", BT),
      item(t("btMaxConnectionsPerTorrent"), "bt_max_connections_per_torrent", BT),
      item(t("btProxyEnabled"), "bt_proxy_enabled", BT),
      item(t("btProxySource"), "bt_proxy_source", BT, PROXY),
      item(t("btProxyPeers"), "bt_proxy_peers", BT, PROXY),
      item(t("appBtProxyOwn"), "proxy_protocol_bt", BT),
      item(t("btMseMode"), "bt_mse_mode", BT),
      item(t("btEnableUtp"), "bt_enable_utp", BT),
      item(t("btUtpCongestion"), "bt_utp_congestion", BT, UTP),
      item(t("btUploadSlots"), "bt_upload_slots", BT),
      item(t("btAnnounceAllTiers"), "bt_announce_all_tiers", BT),
      item(t("btAnnounceAllTrackers"), "bt_announce_all_trackers", BT),
      item(t("btI2pEnabled"), "bt_i2p_enabled", BT),
      item(t("btI2pSamHost"), "bt_i2p_sam_host", BT, I2P),
      item(t("btI2pSamPort"), "bt_i2p_sam_port", BT, I2P),
      item(t("btI2pMixed"), "bt_i2p_mixed", BT, I2P),
    ],
    component: BtPage,
  });
  registerSettingsPage({
    id: "btGuard",
    scope: "host",
    group: "protocol",
    order: 20,
    title: () => t("btGuardTab"),
    icon: "shield-check",
    value: () => onOff("bt_guard_enabled"),
    keywords: () => [
      ...t("btGuardKeywords").split(",").map((text) => ({ text })),
      { text: t("btGuardTabBans") },
      { text: t("btGuardTabEvents") },
      item(t("btGuardEnabled"), "bt_guard_enabled"),
      item(t("btGuardRuleExcessive"), "bt_guard_rule_excessive", GUARD),
      item(t("btGuardRuleRerequest"), "bt_guard_rule_rerequest", GUARD),
      item(t("btGuardRuleRewind"), "bt_guard_rule_rewind", GUARD),
      item(t("btGuardRuleLag"), "bt_guard_rule_lag", GUARD),
      item(t("btGuardRuleFingerprint"), "bt_guard_rule_fingerprint", GUARD),
      item(t("btGuardClientRules"), "bt_guard_client_rules", GUARD),
      item(t("btGuardCloudEnabled"), "bt_guard_cloud_enabled", GUARD),
      item(t("btGuardCloudMode"), "bt_guard_cloud_mode", GUARD, CLOUD),
      item(t("btGuardFilterUrls"), "bt_guard_filter_urls", GUARD),
      item(t("btGuardDownloadingMaxAction"), "bt_guard_downloading_max_action", GUARD),
      item(t("btGuardThrottleKib"), "bt_guard_throttle_kib", GUARD),
      item(t("btGuardBanBaseHours"), "bt_guard_ban_base_hours", GUARD),
      item(t("btGuardBanMaxDays"), "bt_guard_ban_max_days", GUARD),
      item(t("btGuardExcessRatio"), "bt_guard_excess_ratio_pct", GUARD),
      item(t("btGuardMinTorrent"), "bt_guard_min_torrent_mib", GUARD),
      item(t("btGuardRewindTolerance"), "bt_guard_rewind_tolerance_pct", GUARD),
      item(t("btGuardIpv6Prefix"), "bt_guard_ipv6_prefix", GUARD),
      item(t("btGuardSkipPrivate"), "bt_guard_skip_private", GUARD),
      item(t("btGuardSkipLan"), "bt_guard_skip_lan", GUARD),
      item(t("btGuardReportEnabled"), "bt_guard_report_enabled"),
    ],
    component: GuardPage,
  });
  registerSettingsPage({
    id: "ed2k",
    scope: "host",
    group: "protocol",
    order: 30,
    title: () => t("settingsCatEd2k"),
    icon: "waypoints",
    keywords: () => [
      item(t("ed2kListenPort"), "ed2k_listen_port"),
      item(t("ed2kEnableUpnp"), "ed2k_enable_upnp"),
      { text: t("ed2kIdCheck") },
      item(t("ed2kServerList"), "ed2k_server_list"),
      item(t("ed2kServerSub"), "ed2k_server_sub_enabled"),
      item(t("ed2kServerSubUrls"), "ed2k_server_sub_urls", SERVER_SUB),
      item(t("ed2kEnableKad"), "ed2k_enable_kad"),
      item(t("ed2kNodesSubUrls"), "ed2k_nodes_dat_url", KAD),
      item(t("appEd2kProxy"), "proxy_protocol_ed2k"),
    ],
    component: Ed2kPage,
  });
  registerRoute("p2pList", (props) => <HostScoped>{() => <ListPage params={props.params} />}</HostScoped>);
  registerRoute("guardBans", () => <HostScoped>{() => <GuardBansPage />}</HostScoped>);
  registerRoute("guardEvents", () => <HostScoped>{() => <GuardEventsPage />}</HostScoped>);
  registerRoute("guardClientRules", () => <HostScoped>{() => <ClientRulesPage />}</HostScoped>);
  registerSheet("guardAddEntry", AddEntrySheet, { hostScoped: true });
  registerSheet("guardClientRule", ClientRuleSheet, { hostScoped: true });
}
