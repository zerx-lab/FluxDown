// 设置键路由表与值规范化（纯逻辑）：云同步目录、daemon 配置值校验、写回覆盖层判定。
// 写回泵见 pages/settings/kit/writeStore.ts；NSH 端共用本文件。

import { daemonConfigField } from './rpc/protocol'
import type { JsonValue } from './rpc/protocol'

// ── 云同步目录（镜像 native/protocol/src/settings.rs SYNC_SETTING_SPECS）──

/** 偏好 / agent 所有、参与云同步的键。 */
export const SYNCED_PREF_KEYS: ReadonlySet<string> = new Set([
  'appearance.theme_mode',
  'appearance.dark_theme',
  'appearance.light_theme',
  'appearance.color_scheme',
  'appearance.custom_color',
  'appearance.custom_themes',
  'appearance.file_icon_pack',
  'general.locale',
  'general.update_channel',
  'general.auto_check_update',
  'general.clipboard_watch',
  'general.floating_ball_enabled',
  'general.floating_ball_active_only',
  'ui.show_sidebar_status',
  'ui.show_sidebar_queues',
  'ui.show_sidebar_category',
  'ui.show_sidebar_rss',
  'ui.show_activity_rss',
  'ui.show_activity_webhooks',
  'ui.show_activity_assistant',
  'ui.show_activity_offline',
  'ui.show_activity_theme',
  'ui.show_activity_account',
  'ui.show_titlebar_pause_all',
  'ui.show_titlebar_resume_all',
  'ui.show_titlebar_settings',
  'ui.show_titlebar_theme',
  'download.remember_last_save_dir',
  'download.notify_on_complete',
  'download.silent_download',
  'download.keep_awake',
  'download.user_agent_presets',
  'desktop.shortcuts.app',
  'desktop.shortcuts.global',
  'desktop.notify_on_fail',
  'desktop.sound.task_started',
  'desktop.sound.task_completed',
  'desktop.sound.task_failed',
  'desktop.sound.queue_started',
  'desktop.sound.queue_finished',
  'custom_categories',
])

/** daemon 存储键 → 云同步键（owner = Daemon 的条目）。 */
export const DAEMON_SYNC_KEYS: Readonly<Record<string, string>> = {
  max_concurrent_tasks: 'download.max_concurrent_tasks',
  default_segments: 'download.default_segments',
  auto_max_connections: 'download.auto_max_connections',
  cdn_multi_enabled: 'download.cdn_multi_enabled',
  cdn_max_nodes: 'download.cdn_max_nodes',
  speed_limit_bytes: 'download.speed_limit_bytes',
  max_auto_retries: 'download.max_auto_retries',
  auto_retry_delay_secs: 'download.auto_retry_delay_secs',
  auto_resume_on_start: 'download.auto_resume_on_start',
  use_server_time: 'download.use_server_time',
  global_user_agent: 'download.global_user_agent',
  bt_enabled: 'bt.enabled',
  bt_enable_dht: 'bt.enable_dht',
  bt_enable_upnp: 'bt.enable_upnp',
  bt_enable_utp: 'bt.enable_utp',
  bt_custom_trackers: 'bt.custom_trackers',
  bt_piece_order: 'bt.piece_order',
  bt_first_last_pieces_first: 'bt.first_last_pieces_first',
  bt_tracker_sub_enabled: 'bt.tracker_sub_enabled',
  bt_tracker_sub_urls: 'bt.tracker_sub_urls',
  bt_seed_ratio_limit: 'bt.seed_ratio_limit',
  bt_seed_post_ratio_limit: 'bt.seed_post_ratio_limit',
  bt_seed_time_limit_minutes: 'bt.seed_time_limit_minutes',
  bt_seed_inactive_time_limit_minutes: 'bt.seed_inactive_time_limit_minutes',
  bt_seed_limit_operator: 'bt.seed_limit_operator',
  bt_seed_then_action: 'bt.seed_then_action',
  bt_seed_max_active: 'bt.seed_max_active',
  bt_guard_enabled: 'bt.guard.enabled',
  bt_guard_rule_excessive: 'bt.guard.rule_excessive',
  bt_guard_rule_rerequest: 'bt.guard.rule_rerequest',
  bt_guard_rule_rewind: 'bt.guard.rule_rewind',
  bt_guard_rule_lag: 'bt.guard.rule_lag',
  bt_guard_rule_fingerprint: 'bt.guard.rule_fingerprint',
  bt_guard_cloud_mode: 'bt.guard.cloud_mode',
  bt_guard_excess_ratio_pct: 'bt.guard.excess_ratio_pct',
  bt_guard_min_torrent_mib: 'bt.guard.min_torrent_mib',
  bt_guard_rewind_tolerance_pct: 'bt.guard.rewind_tolerance_pct',
  bt_guard_throttle_kib: 'bt.guard.throttle_kib',
  bt_guard_ban_base_hours: 'bt.guard.ban_base_hours',
  bt_guard_ban_max_days: 'bt.guard.ban_max_days',
  bt_guard_downloading_max_action: 'bt.guard.downloading_max_action',
  bt_guard_skip_private: 'bt.guard.skip_private',
  bt_guard_skip_lan: 'bt.guard.skip_lan',
  bt_guard_ipv6_prefix: 'bt.guard.ipv6_prefix',
  bt_guard_filter_urls: 'bt.guard.filter_urls',
  bt_guard_client_rules: 'bt.guard.client_rules',
  bt_guard_cloud_enabled: 'bt.guard.cloud_enabled',
  ed2k_enable_kad: 'ed2k.enable_kad',
  ed2k_enable_upnp: 'ed2k.enable_upnp',
  ed2k_server_list: 'ed2k.server_list',
  ed2k_server_sub_enabled: 'ed2k.server_sub_enabled',
  ed2k_server_sub_urls: 'ed2k.server_sub_urls',
  file_exists_behavior: 'download.file_exists_behavior',
  file_missing_action: 'download.file_missing_action',
  dedup_same_url: 'download.dedup_same_url',
  hash_after_download: 'download.hash_after_download',
  hash_algorithm: 'download.hash_algorithm',
  completed_record_retention_days: 'download.completed_record_retention_days',
  upload_limit_bytes: 'download.upload_limit_bytes',
  component_mirror_base: 'general.component_mirror_base',
  bt_enable_lsd: 'bt.enable_lsd',
  bt_enable_webseed: 'bt.enable_webseed',
  bt_announce_all_tiers: 'bt.announce_all_tiers',
  bt_announce_all_trackers: 'bt.announce_all_trackers',
  bt_selection_auto_default: 'bt.selection_auto_default',
  bt_seed_enabled: 'bt.seed_enabled',
  bt_auto_reseed: 'bt.auto_reseed',
  bt_mse_mode: 'bt.mse_mode',
  bt_utp_congestion: 'bt.utp_congestion',
  bt_seed_time_limit_unit: 'bt.seed_time_limit_unit',
  bt_seed_inactive_time_limit_unit: 'bt.seed_inactive_time_limit_unit',
  bt_upload_slots: 'bt.upload_slots',
  bt_max_connections: 'bt.max_connections',
  bt_max_connections_per_torrent: 'bt.max_connections_per_torrent',
  bt_proxy_enabled: 'bt.proxy_enabled',
  bt_proxy_peers: 'bt.proxy_peers',
  bt_proxy_source: 'bt.proxy_source',
  bt_i2p_enabled: 'bt.i2p_enabled',
  bt_i2p_mixed: 'bt.i2p_mixed',
  proxy_mode: 'proxy.mode',
  proxy_type: 'proxy.type',
  proxy_host: 'proxy.host',
  proxy_port: 'proxy.port',
  proxy_username: 'proxy.username',
  proxy_no_list: 'proxy.no_list',
  proxy_protocol_http: 'proxy.protocol_http',
  proxy_protocol_ftp: 'proxy.protocol_ftp',
  proxy_protocol_hls: 'proxy.protocol_hls',
  proxy_protocol_dash: 'proxy.protocol_dash',
  proxy_protocol_bt: 'proxy.protocol_bt',
  proxy_protocol_ed2k: 'proxy.protocol_ed2k',
  proxy_rules: 'proxy.rules',
}

/** daemon 配置键对应的同步目录键；目录外的键为 `undefined`（设置行据此决定是否显示云标记）。 */
export function daemonSyncKey(configKey: string): string | undefined {
  return DAEMON_SYNC_KEYS[configKey]
}

/** agent 偏好键对应的同步目录键（偏好键本身就是目录键）；目录外为 `undefined`。 */
export function prefSyncKey(prefKey: string): string | undefined {
  return SYNCED_PREF_KEYS.has(prefKey) ? prefKey : undefined
}

// ── 值规范化（镜像 normalize_daemon_config_value）──

/** 规范化 daemon 配置值；非法返回 Error（消息为可展示细节）。 */
export function normalizeDaemonValue(key: string, value: string): string | Error {
  const field = daemonConfigField(key)
  if (!field) return new Error(`unknown config key: ${key}`)
  switch (field.kind) {
    case 'readOnly':
      return new Error(`${key} is read-only`)
    case 'bool': {
      const v = value.trim()
      if (v === 'true' || v === '1') return 'true'
      if (v === 'false' || v === '0') return 'false'
      return new Error(`${key}: expected boolean`)
    }
    case 'integer': {
      const v = value.trim()
      if (!/^[+-]?\d+$/.test(v)) return new Error(`${key}: expected integer`)
      const parsed = Number.parseInt(v, 10)
      const min = field.min ?? Number.MIN_SAFE_INTEGER
      const max = field.max ?? Number.MAX_SAFE_INTEGER
      if (parsed < min || parsed > max) return new Error(`${key}: must be between ${min} and ${max}`)
      return String(parsed)
    }
    case 'float': {
      const parsed = Number.parseFloat(value.trim())
      if (!Number.isFinite(parsed) || parsed < (field.min ?? 0)) return new Error(`${key}: must be a finite number >= ${field.min ?? 0}`)
      return String(parsed)
    }
    case 'enum': {
      const v = value.trim()
      return field.options?.includes(v) ? v : new Error(`${key}: must be one of ${field.options?.join(', ')}`)
    }
    case 'text': {
      if (key !== 'bt_file_rule_policy' || value === '') return value.trim()
      // Rust trims Unicode White_Space, unlike JS trim() for U+0085 and U+FEFF.
      const start = value.search(/\P{White_Space}/u)
      if (start < 0) return new Error(`${key}: expected a BT file rule object or an empty string`)
      const whitespace = /\p{White_Space}/u
      let end = value.length
      while (end > start + 1 && whitespace.test(value.charAt(end - 1))) end--
      return value.slice(start, end)
    }
  }
}

/** 规范化后的 daemon wire 字符串 → 同步目录的 JSON 值；`specKey` 为同步键。 */
export function daemonWireToJson(specKey: string, wire: string): JsonValue {
  const field = daemonConfigField(Object.entries(DAEMON_SYNC_KEYS).find(([, spec]) => spec === specKey)?.[0] ?? '')
  switch (field?.kind) {
    case 'bool':
      return wire === 'true'
    case 'integer':
    case 'float': {
      const n = Number(wire)
      return Number.isFinite(n) ? n : null
    }
    default:
      return wire
  }
}

/** 覆盖层是否仍有效；快照被外部改成别的值时返回 undefined（回落到快照）。 */
export function resolveDaemonOverlay(
  overlay: string | undefined,
  baseline: string | undefined,
  snapshot: string | undefined,
): string | undefined {
  if (overlay === undefined) return undefined
  if (snapshot !== undefined && snapshot !== baseline && snapshot !== overlay) return undefined
  return overlay
}
