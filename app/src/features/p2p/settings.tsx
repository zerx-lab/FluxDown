// BT、防吸血、做种、Tracker 与 eD2K 的设置页。
import { t } from "../../i18n";
import {
  HostScoped,
  registerRoute,
  registerSettingsPage,
  registerSettingsPart,
  registerSheet,
  type SettingsKeyword,
  type SettingsPageEntry,
} from "../../shell";
import type { NoParams } from "../../shell/routes";
import { listEntries } from "../../shared/settings";
import { settings } from "../../store";
import { AddEntrySheet } from "./settings/AddEntrySheet";
import { BtI2pPage, BtPeersPage, BtPortPage } from "./settings/BtNetwork";
import { BtPage, BtStopPage } from "./settings/BtPage";
import { ClientRuleSheet } from "./settings/ClientRuleSheet";
import { ClientRulesPage } from "./settings/ClientRulesPage";
import { Ed2kNodesPage, Ed2kPage, Ed2kServersPage } from "./settings/Ed2kPage";
import { GuardBansPage } from "./settings/GuardBansPage";
import { GuardEventsPage } from "./settings/GuardEventsPage";
import { GuardPage } from "./settings/GuardPage";
import { type ListName, ListPage } from "./settings/lists";
import { BtProxySection, ProtocolRows, UploadLimit } from "./settings/proxyParts";

declare module "../../shell/routes" {
  interface Routes {
    /** 编辑一份清单，如 Tracker 或服务器。 */
    p2pList: { list: ListName };
    guardClientRules: NoParams;
  }
  interface Sheets {
    guardAddEntry: NoParams;
    /** 编辑一条客户端规则；null 为新增。 */
    guardClientRule: { ruleId: string | null };
  }
}

const onOff = (key: string): string => t(settings.flag(key) ? "setValueOn" : "setValueOff");

/** 决定其他条目是否显示的开关。 */
interface Gate {
  key: string;
  title: () => string;
}

const BT: Gate = { key: "bt_enabled", title: () => t("setBtEnabled") };
const TRACKER_SUB: Gate = { key: "bt_tracker_sub_enabled", title: () => t("setBtTrackerSub") };
const SEED: Gate = { key: "bt_seed_enabled", title: () => t("setBtSeedEnabled") };
const PROXY: Gate = { key: "bt_proxy_enabled", title: () => t("setBtProxyEnabled") };
const UTP: Gate = { key: "bt_enable_utp", title: () => t("setBtEnableUtp") };
const I2P: Gate = { key: "bt_i2p_enabled", title: () => t("setBtI2pEnabled") };
const GUARD: Gate = { key: "bt_guard_enabled", title: () => t("setBtGuardEnabled") };
const CLOUD: Gate = { key: "bt_guard_cloud_enabled", title: () => t("setBtGuardCloudEnabled") };
const SERVER_SUB: Gate = { key: "ed2k_server_sub_enabled", title: () => t("setEd2kServerSub") };
const KAD: Gate = { key: "ed2k_enable_kad", title: () => t("setEd2kEnableKad") };

/** 一个条目的搜索词。所依赖的开关（由外到内）没有打开时，指向那个开关并写明要先打开它。 */
function item(text: string, focus: string, ...gates: readonly Gate[]): SettingsKeyword {
  const closed = gates.find(({ key }) => !settings.flag(key));
  return closed === undefined ? { text, focus } : { text, focus: closed.key, note: t("appHostSetTurnOnFirst", { name: closed.title() }) };
}

/** 依赖开关的子页：开关没有打开时用不了，指回放着那个开关的页。 */
const needs = (page: string, ...gates: readonly Gate[]): Pick<SettingsPageEntry, "available" | "instead"> => {
  const closed = () => gates.find(({ key }) => !settings.flag(key));
  return {
    available: () => {
      const gate = closed();
      return gate === undefined ? null : t("setNeedsOn", { name: gate.title() });
    },
    instead: () => {
      const gate = closed();
      return gate === undefined ? null : { page, focus: gate.key };
    },
  };
};

/** 停止做种的条件填了哪些；都没填时一直做种。 */
const STOP_KEYS = ["bt_seed_ratio_limit", "bt_seed_post_ratio_limit", "bt_seed_time_limit_minutes", "bt_seed_inactive_time_limit_minutes"];
const stopValue = (): string => {
  const count = STOP_KEYS.filter((key) => settings.number(key) > 0).length;
  return count === 0 ? t("setStopNever") : t("setValueItems", { n: count });
};
const portValue = (): string => {
  const [start, end] = [settings.number("bt_port_start"), settings.number("bt_port_end")];
  return start === end ? String(start) : `${start}-${end}`;
};
const countOf = (key: string, format: "lines" | "comma"): number => listEntries(format, settings.text(key)).length;

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerParts();
  registerBt();
  registerGuard();
  registerEd2k();
  registerRoute("p2pList", (props) => <HostScoped>{() => <ListPage params={props.params} />}</HostScoped>);
  registerRoute("guardClientRules", () => <HostScoped>{() => <ClientRulesPage />}</HostScoped>);
  registerSheet("guardAddEntry", AddEntrySheet, { hostScoped: true });
  registerSheet("guardClientRule", ClientRuleSheet, { hostScoped: true });
}

/** 放在公共设置页里的条目，与电脑端的位置相同。 */
function registerParts(): void {
  registerSettingsPart({
    page: "speed",
    slot: "limits",
    keywords: () => [item(t("setUploadLimit"), "upload_limit_bytes")],
    component: UploadLimit,
  });
  registerSettingsPart({
    page: "proxyProtocols",
    slot: "rows",
    keywords: () => [
      item(t("appBtProxyOwn"), "proxy_protocol_bt"),
      item(t("appEd2kProxy"), "proxy_protocol_ed2k"),
    ],
    component: ProtocolRows,
  });
  registerSettingsPart({
    page: "proxyProtocols",
    slot: "sections",
    keywords: () => [
      item(`${t("setPageBt")} ${t("setBtProxyEnabled")}`, "bt_proxy_enabled"),
      item(t("setBtProxySource"), "bt_proxy_source", PROXY),
      item(t("setBtProxyPeers"), "bt_proxy_peers", PROXY),
    ],
    component: BtProxySection,
  });
}

function registerBt(): void {
  registerSettingsPage({
    id: "bt",
    scope: "host",
    group: "network",
    order: 10,
    title: () => t("setPageBt"),
    icon: "magnet",
    keywords: () => [
      item(t("setBtEnabled"), "bt_enabled"),
      item(t("setBtPieceOrder"), "bt_piece_order", BT),
      item(t("setBtFirstLastPiecesFirstDefault"), "bt_first_last_pieces_first", BT),
      item(t("setBtSelectionAutoDefault"), "bt_selection_auto_default", BT),
      item(t("setBtSeedEnabled"), "bt_seed_enabled", BT),
      item(t("setBtAutoReseed"), "bt_auto_reseed", BT, SEED),
      item(t("setBtSeedMaxActive"), "bt_seed_max_active", BT, SEED),
    ],
    value: () => onOff("bt_enabled"),
    component: BtPage,
  });
  registerSettingsPage({
    id: "btStop",
    scope: "host",
    parent: "bt",
    order: 1,
    title: () => t("setSubBtStop"),
    icon: "magnet",
    keywords: () => [
      item(t("setBtSeedConditionsOperator"), "bt_seed_limit_operator"),
      item(t("setBtSeedRatioLimit"), "bt_seed_ratio_limit"),
      item(t("setBtSeedPostRatioLimit"), "bt_seed_post_ratio_limit"),
      item(t("setBtSeedTimeLimit"), "bt_seed_time_limit_minutes"),
      item(t("setBtSeedInactiveTimeLimit"), "bt_seed_inactive_time_limit_minutes"),
      item(t("setBtSeedThenAction"), "bt_seed_then_action"),
    ],
    ...needs("bt", BT, SEED),
    value: stopValue,
    component: BtStopPage,
  });
  registerSettingsPage({
    id: "btPort",
    scope: "host",
    parent: "bt",
    order: 2,
    title: () => t("setSubBtPort"),
    icon: "magnet",
    keywords: () => [
      item(t("setBtListenPortStart"), "bt_port_start"),
      item(t("setBtListenPortEnd"), "bt_port_end"),
      item(t("setBtEnableUpnp"), "bt_enable_upnp"),
      item(t("setBtMseMode"), "bt_mse_mode"),
      item(t("setBtEnableUtp"), "bt_enable_utp"),
      item(t("setBtUtpCongestion"), "bt_utp_congestion", UTP),
      item(t("setBtMaxConnections"), "bt_max_connections"),
      item(t("setBtMaxConnectionsPerTorrent"), "bt_max_connections_per_torrent"),
      item(t("setBtUploadSlots"), "bt_upload_slots"),
    ],
    ...needs("bt", BT),
    value: portValue,
    component: BtPortPage,
  });
  registerSettingsPage({
    id: "btPeers",
    scope: "host",
    parent: "bt",
    order: 3,
    title: () => t("setSubBtPeers"),
    icon: "magnet",
    keywords: () => [
      item(t("setBtTrackerList"), "bt_custom_trackers"),
      item(t("setBtTrackerSub"), "bt_tracker_sub_enabled"),
      item(t("setBtTrackerSubUrls"), "bt_tracker_sub_urls", TRACKER_SUB),
      item(t("setBtAnnounceAllTiers"), "bt_announce_all_tiers"),
      item(t("setBtAnnounceAllTrackers"), "bt_announce_all_trackers"),
      item(t("setBtEnableDht"), "bt_enable_dht"),
      item(t("setBtEnableLsd"), "bt_enable_lsd"),
      item(t("setBtEnableWebseed"), "bt_enable_webseed"),
    ],
    ...needs("bt", BT),
    value: () => {
      const count = countOf("bt_custom_trackers", "lines");
      return count > 0 ? t("setValueTrackers", { n: count }) : settings.flag(TRACKER_SUB.key) ? t("setValueSubscribed") : t("setValueUnset");
    },
    component: BtPeersPage,
  });
  registerSettingsPage({
    id: "btI2p",
    scope: "host",
    parent: "bt",
    order: 4,
    title: () => t("setSubBtI2p"),
    icon: "magnet",
    keywords: () => [
      item(t("setBtI2pEnabled"), "bt_i2p_enabled"),
      item(t("setBtI2pSamHost"), "bt_i2p_sam_host", I2P),
      item(t("setBtI2pSamPort"), "bt_i2p_sam_port", I2P),
      item(t("setBtI2pMixed"), "bt_i2p_mixed", I2P),
    ],
    ...needs("bt", BT),
    value: () => onOff("bt_i2p_enabled"),
    component: BtI2pPage,
  });
}

function registerGuard(): void {
  registerSettingsPage({
    id: "btGuard",
    scope: "host",
    parent: "bt",
    order: 5,
    title: () => t("setSubBtGuard"),
    icon: "shield-check",
    keywords: () => [
      ...t("btGuardKeywords").split(",").map((text) => ({ text })),
      item(t("setBtGuardEnabled"), "bt_guard_enabled"),
      item(t("setBtGuardRuleExcessive"), "bt_guard_rule_excessive", GUARD),
      item(t("setBtGuardRuleRerequest"), "bt_guard_rule_rerequest", GUARD),
      item(t("setBtGuardRuleRewind"), "bt_guard_rule_rewind", GUARD),
      item(t("setBtGuardRuleLag"), "bt_guard_rule_lag", GUARD),
      item(t("setBtGuardRuleFingerprint"), "bt_guard_rule_fingerprint", GUARD),
      item(t("btGuardClientRules"), "bt_guard_client_rules", GUARD),
      item(t("setBtGuardCloudEnabled"), "bt_guard_cloud_enabled", GUARD),
      item(t("setBtGuardCloudMode"), "bt_guard_cloud_mode", GUARD, CLOUD),
      item(t("setBtGuardFilterUrls"), "bt_guard_filter_urls", GUARD),
      item(t("setBtGuardDownloadingMaxAction"), "bt_guard_downloading_max_action", GUARD),
      item(t("setBtGuardThrottleKib"), "bt_guard_throttle_kib", GUARD),
      item(t("setBtGuardBanBaseHours"), "bt_guard_ban_base_hours", GUARD),
      item(t("setBtGuardBanMaxDays"), "bt_guard_ban_max_days", GUARD),
      item(t("setBtGuardExcessRatio"), "bt_guard_excess_ratio_pct", GUARD),
      item(t("setBtGuardMinTorrent"), "bt_guard_min_torrent_mib", GUARD),
      item(t("setBtGuardRewindTolerance"), "bt_guard_rewind_tolerance_pct", GUARD),
      item(t("setBtGuardIpv6Prefix"), "bt_guard_ipv6_prefix", GUARD),
      item(t("setBtGuardSkipPrivate"), "bt_guard_skip_private", GUARD),
      item(t("setBtGuardSkipLan"), "bt_guard_skip_lan", GUARD),
      item(t("setBtGuardReportEnabled"), "bt_guard_report_enabled"),
    ],
    ...needs("bt", BT),
    value: () => onOff("bt_guard_enabled"),
    component: GuardPage,
  });
  registerSettingsPage({
    id: "btBans",
    scope: "host",
    parent: "bt",
    order: 6,
    title: () => t("setSubBtBans"),
    icon: "ban",
    keywords: () => [{ text: t("setSecGuard") }],
    ...needs("bt", BT),
    component: GuardBansPage,
  });
  registerSettingsPage({
    id: "btEvents",
    scope: "host",
    parent: "bt",
    order: 7,
    title: () => t("setSubBtEvents"),
    icon: "history",
    keywords: () => [{ text: t("setSecGuard") }],
    ...needs("bt", BT),
    component: GuardEventsPage,
  });
}

function registerEd2k(): void {
  registerSettingsPage({
    id: "ed2k",
    scope: "host",
    group: "network",
    order: 20,
    title: () => t("setPageEd2k"),
    icon: "waypoints",
    keywords: () => [
      item(t("setEd2kEnableKad"), "ed2k_enable_kad"),
      item(t("setEd2kListenPort"), "ed2k_listen_port"),
      item(t("setEd2kEnableUpnp"), "ed2k_enable_upnp"),
      { text: t("ed2kIdCheck") },
    ],
    component: Ed2kPage,
  });
  registerSettingsPage({
    id: "ed2kServers",
    scope: "host",
    parent: "ed2k",
    order: 1,
    title: () => t("setSubEd2kServers"),
    icon: "waypoints",
    keywords: () => [
      item(t("setEd2kServerList"), "ed2k_server_list"),
      item(t("setEd2kServerSub"), "ed2k_server_sub_enabled"),
      item(t("setEd2kServerSubUrls"), "ed2k_server_sub_urls", SERVER_SUB),
    ],
    value: () => {
      const count = countOf("ed2k_server_list", "comma");
      return count > 0 ? t("setValueServers", { n: count }) : settings.flag(SERVER_SUB.key) ? t("setValueSubscribed") : t("setValueUnset");
    },
    component: Ed2kServersPage,
  });
  registerSettingsPage({
    id: "ed2kNodes",
    scope: "host",
    parent: "ed2k",
    order: 2,
    title: () => t("setSubEd2kNodes"),
    icon: "waypoints",
    keywords: () => [
      item(t("setEd2kNodesSubUrls"), "ed2k_nodes_dat_url"),
      { text: t("ed2kKadBootstrap") },
    ],
    ...needs("ed2k", KAD),
    value: () => t("setValueSubscriptions", { n: countOf("ed2k_nodes_dat_url", "lines") }),
    component: Ed2kNodesPage,
  });
}
