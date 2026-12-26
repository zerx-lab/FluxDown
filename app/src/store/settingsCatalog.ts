// 设置键的目录：默认值、取值类型，以及写入走哪条通道。
// daemon 键的类型与默认值来自协议目录；这里只补主机偏好的默认值与旧主机的通道差别。
import type { JsonValue } from "../shared/protocol";
import { daemonConfigField } from "../shared/protocol";
import { DAEMON_SYNC_KEYS, daemonWireToJson, normalizeDaemonValue, SYNCED_PREF_KEYS } from "../shared/settings";

/** 主机没有存过时的值；不在表里的偏好没有默认值，读出来是 `null`。 */
const PREFERENCE_DEFAULTS: Readonly<Record<string, JsonValue>> = {
  "appearance.theme_mode": "system",
  "appearance.color_scheme": "blue",
  "general.auto_check_update": true,
  "general.clipboard_watch": false,
  analytics_enabled: true,
  "ui.show_sidebar_status": true,
  "ui.show_sidebar_queues": true,
  "ui.show_sidebar_category": true,
  "ui.show_sidebar_rss": true,
  "ui.show_sidebar_devices": true,
  "ui.show_activity_rss": true,
  "ui.show_activity_webhooks": true,
  "ui.show_activity_assistant": true,
  "ui.show_activity_offline": true,
  "ui.show_activity_theme": true,
  "download.remember_last_save_dir": false,
  "download.notify_on_complete": true,
  "download.silent_download": false,
  "download.silent_auto_category": true,
  "download.silent_skip_selection": false,
  "download.keep_awake": false,
  "download.capture_device_rules": "",
  "diagnostics.log_level": "auto",
};

/**
 * 第 2 代同步目录加入的 daemon 键（`native/protocol/src/settings.rs`）。旧主机的目录里没有它们，会把
 * 偏好通道里的这些键当成普通偏好存下、不写配置；直接改配置在新旧主机上都有效，新主机仍会同步出去。
 */
const DIRECT_DAEMON_KEYS: ReadonlySet<string> = new Set([
  "file_exists_behavior",
  "file_missing_action",
  "dedup_same_url",
  "hash_after_download",
  "hash_algorithm",
  "completed_record_retention_days",
  "upload_limit_bytes",
  "component_mirror_base",
  "bt_enable_lsd",
  "bt_enable_webseed",
  "bt_announce_all_tiers",
  "bt_announce_all_trackers",
  "bt_selection_auto_default",
  "bt_seed_enabled",
  "bt_auto_reseed",
  "bt_mse_mode",
  "bt_utp_congestion",
  "bt_seed_time_limit_unit",
  "bt_seed_inactive_time_limit_unit",
  "bt_upload_slots",
  "bt_max_connections",
  "bt_max_connections_per_torrent",
  "bt_proxy_enabled",
  "bt_proxy_peers",
  "bt_proxy_source",
  "bt_i2p_enabled",
  "bt_i2p_mixed",
  "proxy_mode",
  "proxy_type",
  "proxy_host",
  "proxy_port",
  "proxy_username",
  "proxy_no_list",
  "proxy_protocol_http",
  "proxy_protocol_ftp",
  "proxy_protocol_hls",
  "proxy_protocol_dash",
  "proxy_protocol_bt",
  "proxy_protocol_ed2k",
  "proxy_rules",
]);

/** 同步键名 → daemon 键；只含要直接写配置的那些。 */
const DIRECT_BY_SYNC_NAME: ReadonlyMap<string, string> = new Map(
  Object.entries(DAEMON_SYNC_KEYS)
    .filter(([key]) => DIRECT_DAEMON_KEYS.has(key))
    .map(([key, name]) => [name, key]),
);

/** 一次写入按通道分好的三份。 */
export interface WritePlan {
  /** `daemon.config.patch`。 */
  config: Record<string, string>;
  /** `agent.preferences.patch`，参与云同步。 */
  synced: Record<string, JsonValue>;
  /** `agent.preferences.patch`，`sync: false`。 */
  local: Record<string, JsonValue>;
}

export const isDaemonKey = (key: string): boolean => daemonConfigField(key) !== undefined;

/** 配置里的文本 → 界面用的值；没存过时为默认值。 */
export function decodeDaemonValue(key: string, wire: string | undefined): JsonValue {
  const field = daemonConfigField(key);
  const text = wire ?? field?.default ?? "";
  switch (field?.kind) {
    case "bool":
      return text === "true" || text === "1";
    case "integer":
    case "float": {
      const parsed = Number(text);
      return text.trim() !== "" && Number.isFinite(parsed) ? parsed : Number(field.default);
    }
    default:
      return text;
  }
}

export const preferenceDefault = (key: string): JsonValue => PREFERENCE_DEFAULTS[key] ?? null;

/** 校验并规范化；非法时返回说明原因的 `Error`。 */
export function normalizeSetting(key: string, value: JsonValue): JsonValue | Error {
  if (!isDaemonKey(key)) return value;
  const wire = normalizeDaemonValue(key, String(value));
  return wire instanceof Error ? wire : decodeDaemonValue(key, wire);
}

export function planWrite(edits: ReadonlyMap<string, JsonValue>): WritePlan {
  const plan: WritePlan = { config: {}, synced: {}, local: {} };
  for (const [key, value] of edits) {
    if (!isDaemonKey(key)) {
      (SYNCED_PREF_KEYS.has(key) ? plan.synced : plan.local)[key] = value;
      continue;
    }
    const wire = normalizeDaemonValue(key, String(value)) as string;
    const syncName = DAEMON_SYNC_KEYS[key];
    if (syncName === undefined || DIRECT_DAEMON_KEYS.has(key)) plan.config[key] = wire;
    else plan.synced[syncName] = daemonWireToJson(syncName, wire);
  }
  return plan;
}

/** 按同步键名给出的偏好写入里，要改为直接写配置的部分。 */
export function splitDirect(values: Readonly<Record<string, JsonValue>>): {
  config: Record<string, string>;
  preferences: Record<string, JsonValue>;
} {
  const config: Record<string, string> = {};
  const preferences: Record<string, JsonValue> = {};
  for (const [name, value] of Object.entries(values)) {
    const key = DIRECT_BY_SYNC_NAME.get(name);
    if (key === undefined) preferences[name] = value;
    else config[key] = String(value);
  }
  return { config, preferences };
}
