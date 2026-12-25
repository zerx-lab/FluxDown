// 同步项的名称与分组。只显示这里登记过的键：没有登记的内容（插件、只在完整版管理的协议设置、
// 比本应用新的主机多出的项）不列出，也不会被任何操作带上，主机上的选择保持原样。
import { t } from "../../i18n";
import type { MessageKey } from "../../i18n";
import type { SyncPendingDto, SyncScopeDto, SyncScopeGroupDto, SyncScopeItemDto } from "../../shared/protocol";
import { collectionScopeOf, RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE } from "../../shared/sync";
import type { IconName } from "../../ui";

/** 词条键；同一词条要加上所在位置才说得清时用函数。 */
export type SyncLabel = MessageKey | (() => string);

export interface SyncGroup {
  /** `SyncScopeGroupDto.id`。 */
  id: string;
  title: MessageKey;
  icon: IconName;
  /** 这一组只影响哪里等补充说明。 */
  note?: MessageKey;
  /** 同步键 → 名称。 */
  labels: Readonly<Record<string, SyncLabel>>;
}

const groups = new Map<string, Omit<SyncGroup, "labels">>();
const labels = new Map<string, SyncLabel>();

/** 登记一组同步项；同一组再次登记时只补充名称。 */
export function registerSyncGroup({ labels: named, ...group }: SyncGroup): void {
  if (!groups.has(group.id)) groups.set(group.id, group);
  for (const [key, label] of Object.entries(named)) labels.set(key, label);
}

export const syncGroup = (id: string): Omit<SyncGroup, "labels"> | undefined => groups.get(id);

/** 这一项在页面上有名称。 */
export const listed = (key: string): boolean => labels.has(key);

export const THEMES = "appearance.custom_themes";

function textOf(label: SyncLabel): string {
  return typeof label === "function" ? label() : t(label);
}

/** 同步键的名称；没有登记时为 null。`label` 是主机给出的名称，只有集合成员与主题用得上。 */
export function syncKeyName(key: string, label: string): string | null {
  const own = labels.get(key);
  if (own !== undefined) return textOf(own);
  const parent = key.startsWith(`${THEMES}.`) ? THEMES : collectionScopeOf(key);
  const scope = parent === null ? undefined : labels.get(parent);
  if (scope === undefined) return null;
  return label === "" || label === key ? textOf(scope) : label;
}

/** 范围树里能显示的部分，次序不变；没有可显示内容的组去掉。 */
export function visibleGroups(scope: SyncScopeDto): SyncScopeGroupDto[] {
  return scope.groups
    .filter((group) => groups.has(group.id))
    .map((group) => ({ ...group, items: group.items.filter((item) => labels.has(item.key)) }))
    .filter((group) => group.items.length > 0);
}

/** 按能否显示分开：能显示的带上名称，其余只计数。 */
export function named<T extends { key: string; label: string }>(items: readonly T[]): { shown: { item: T; name: string }[]; others: number } {
  const shown: { item: T; name: string }[] = [];
  for (const item of items) {
    const name = syncKeyName(item.key, item.label);
    if (name !== null) shown.push({ item, name });
  }
  return { shown, others: items.length - shown.length };
}

export const itemName = (item: SyncScopeItemDto): string => syncKeyName(item.key, item.label) ?? item.label;

/** 缺的权限与功能在手机上补不了，只说明不支持。 */
const PENDING_TITLES: Readonly<Record<SyncPendingDto["kind"], MessageKey>> = {
  credentials: "syncPendingCredentials",
  incoming: "syncPendingIncoming",
  bulkDelete: "syncPendingBulkDelete",
  consent: "syncStateUnsupported",
  needsPlugin: "syncStateUnsupported",
};

const isPendingKind = (reason: string): reason is SyncPendingDto["kind"] => reason in PENDING_TITLES;

/** 为什么待处理。`reason` 是待处理的种类；本应用不认识的只写「待处理」。 */
export const pendingTitle = (reason = ""): string => t(isPendingKind(reason) ? PENDING_TITLES[reason] : "syncPendingTitle");

/** 整组已关，但有单独开过的成员仍在同步：写明数量；没有时为 null。 */
export function separatelySynced(items: readonly SyncScopeItemDto[]): string | null {
  const n = items.flatMap((item) => (item.synced ? [] : (item.children ?? []))).filter((member) => member.synced).length;
  return n > 0 ? t("appSyncSeparate", { n }) : null;
}

const sound = (name: MessageKey) => () => t("appSyncSound", { name: t(name) });
const sidebar = (name: MessageKey) => () => t("appSyncSidebar", { name: t(name) });
const activityBar = (name: MessageKey) => () => t("appSyncActivityBar", { name: t(name) });
const titleBar = (name: MessageKey) => () => t("appSyncTitleBar", { name: t(name) });

export function registerCommonGroups(): void {
  registerSyncGroup({
    id: "appearance",
    title: "syncScopeAppearance",
    icon: "palette",
    labels: {
      "appearance.theme_mode": "themeMode",
      "appearance.dark_theme": "themeDarkTheme",
      "appearance.light_theme": "themeLightTheme",
      "appearance.color_scheme": "themeColor",
      "appearance.custom_color": "appSyncCustomColor",
      [THEMES]: "appSyncCustomThemes",
      "appearance.file_icon_pack": "fileIconPack",
    },
  });
  registerSyncGroup({
    id: "general",
    title: "syncScopeGeneral",
    icon: "settings-2",
    labels: {
      "general.locale": "language",
      "general.update_channel": "updateChannel",
      "general.auto_check_update": "autoCheckUpdate",
      "general.clipboard_watch": "clipboardWatch",
      "general.floating_ball_enabled": "floatingBall",
      "general.floating_ball_active_only": () => t("appSyncFloatingBall", { name: t("floatingBallActiveOnly") }),
      "desktop.shortcuts.app": "appSyncShortcutsApp",
      "desktop.shortcuts.global": "appSyncShortcutsGlobal",
    },
  });
  registerSyncGroup({
    id: "ui",
    title: "syncScopeUi",
    icon: "layout-grid",
    note: "appSyncDesktopOnly",
    labels: {
      "ui.show_sidebar_status": sidebar("showSidebarStatus"),
      "ui.show_sidebar_queues": sidebar("showSidebarQueues"),
      "ui.show_sidebar_category": sidebar("showSidebarCategory"),
      "ui.show_sidebar_rss": sidebar("showSidebarRss"),
      "ui.show_activity_rss": activityBar("showActivityRss"),
      "ui.show_activity_webhooks": activityBar("showActivityWebhooks"),
      "ui.show_activity_offline": activityBar("showActivityOffline"),
      "ui.show_activity_assistant": activityBar("showActivityAssistant"),
      "ui.show_activity_theme": activityBar("showActivityTheme"),
      "ui.show_activity_account": activityBar("showActivityAccount"),
      "ui.show_titlebar_pause_all": titleBar("showTitlebarPauseAll"),
      "ui.show_titlebar_resume_all": titleBar("showTitlebarResumeAll"),
      "ui.show_titlebar_settings": titleBar("showTitlebarSettings"),
      "ui.show_titlebar_theme": titleBar("showTitlebarTheme"),
    },
  });
  registerSyncGroup({
    id: "download",
    title: "syncScopeDownload",
    icon: "download",
    labels: {
      "download.max_concurrent_tasks": "maxConcurrent",
      "download.default_segments": "defaultThreads",
      "download.auto_max_connections": "autoMaxConnections",
      "download.cdn_multi_enabled": "cdnMultiEnabled",
      "download.cdn_max_nodes": "cdnMaxNodes",
      "download.speed_limit_bytes": "speedLimit",
      "download.max_auto_retries": "autoRetryCount",
      "download.auto_retry_delay_secs": "autoRetryDelay",
      "download.auto_resume_on_start": "autoResumeOnStart",
      "download.remember_last_save_dir": "rememberLastSaveDir",
      "download.use_server_time": "useServerTime",
      "download.global_user_agent": "userAgent",
      "download.user_agent_presets": "appSyncUserAgentPresets",
      "download.silent_download": "silentDownload",
      "download.keep_awake": "keepAwakeWhileDownloading",
      "download.file_exists_behavior": "fileExistsBehavior",
      "download.file_missing_action": "fileMissingAction",
      "download.dedup_same_url": "mobileDedupSameUrl",
      "download.hash_after_download": "hashAfterDownload",
      "download.hash_algorithm": "hashAlgorithm",
      "download.completed_record_retention_days": "completedRecordRetention",
    },
  });
  registerSyncGroup({
    id: "notify",
    title: "syncScopeNotify",
    icon: "bell",
    labels: {
      "download.notify_on_complete": "notifyOnComplete",
      "desktop.notify_on_fail": "notifyOnFailure",
      "desktop.sound.task_started": sound("soundTaskStarted"),
      "desktop.sound.task_completed": sound("soundTaskCompleted"),
      "desktop.sound.task_failed": sound("soundTaskFailed"),
      "desktop.sound.queue_started": sound("soundQueueStarted"),
      "desktop.sound.queue_finished": sound("soundQueueFinished"),
    },
  });
  registerSyncGroup({
    id: "proxy",
    title: "syncScopeProxy",
    icon: "globe",
    note: "appSyncProxyNote",
    labels: {
      "proxy.mode": "proxySettings",
      "proxy.type": "proxyType",
      "proxy.host": "proxyHost",
      "proxy.port": "proxyPort",
      "proxy.username": "proxyUsername",
      "proxy.no_list": "proxyNoList",
      "proxy.protocol_http": "proxyProtocolHttp",
      "proxy.protocol_ftp": "proxyProtocolFtp",
      "proxy.protocol_hls": "proxyProtocolHls",
      "proxy.protocol_dash": "proxyProtocolDash",
      "proxy.rules": "proxyRulesTitle",
    },
  });
  registerSyncGroup({
    id: "categories",
    title: "syncScopeCategories",
    icon: "tag",
    note: "appSyncCategoriesNote",
    labels: { custom_categories: "customCategories" },
  });
  registerSyncGroup({
    id: "rss",
    title: "syncScopeRss",
    icon: "rss",
    labels: { [RSS_SOURCES_SCOPE]: "syncScopeRss" },
  });
  registerSyncGroup({
    id: "webhooks",
    title: "syncScopeWebhooks",
    icon: "webhook",
    labels: { [WEBHOOK_ENDPOINTS_SCOPE]: "syncScopeWebhooks" },
  });
}
