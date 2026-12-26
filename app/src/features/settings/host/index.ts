// 存在当前主机上的下载与网络设置。分类、次序与子页和电脑端设置相同。
import { t } from "../../../i18n";
import { SAVE_DIR_HISTORY_ENABLED_PREF } from "../../../shared/files";
import { SITE_REQUEST_HEADERS_KEY, SITE_USER_AGENT_RULES_KEY } from "../../../shared/settings";
import { registerSettingsPage, registerSheet, type SettingsKeyword } from "../../../shell";
import { settings } from "../../../store";
import { DEFAULT_QUEUE } from "../../queues/DefaultQueueRow";
import { CategoriesPage, CategorySheet } from "./CategoriesPage";
import { categories } from "./categories";
import { FilesPage } from "./FilesPage";
import { hostHas } from "./hostKeys";
import {
  hasProtocols,
  PROTOCOLS,
  protocolsValue,
  proxyModeName,
  ProxyPage,
  ProxyProtocolsPage,
  proxyRulesValue,
  proxyServerName,
  ProxyServerPage,
} from "./ProxyPage";
import { ProxyRuleSheet, ProxyRulesPage } from "./ProxyRules";
import { SiteAgentSheet, SiteAgentsPage, siteAgentsValue } from "./SiteAgents";
import { SiteCredentialSheet, SiteCredentialsPage } from "./SiteCredentials";
import { SiteHeadersPage, SiteHeadersSheet, siteHeadersValue } from "./SiteHeaders";
import { SitesPage } from "./SitesPage";
import { BoostPage, SpeedPage } from "./SpeedPage";
import { AUTO_CATEGORY, SILENT, SKIP_CHOICES, TasksPage } from "./TasksPage";

declare module "../../../shell/routes" {
  interface Sheets {
    /** 编辑一条站点代理规则；没有 `id` 时新建。 */
    proxyRule: { id?: string };
    /** 编辑一个网站的凭据；没有 `site` 时新建。 */
    siteCredential: { site?: string; user?: string };
    /** 编辑一条按网站的 User-Agent；没有 `index` 时新建。 */
    siteAgent: { index?: number };
    /** 编辑一个网站的请求头；没有 `origin` 时新建。 */
    siteHeaders: { origin?: string };
    /** 编辑一个分类；没有 `id` 时新建。 */
    category: { id?: string };
  }
}

/** 逗号分隔的别名，都定位到同一项。 */
const aliases = (text: string, focus?: string): SettingsKeyword[] => text.split(",").map((each) => ({ text: each, focus }));

/** 当前主机不认识的键不显示，也不该被搜到。 */
const supported = (keywords: SettingsKeyword[]): SettingsKeyword[] =>
  keywords.filter(({ focus }) => focus === undefined || hostHas(focus));

/** 由开关或另一项的取值决定显示与否的条目；没有显示时说明先改哪一项，并定位到那一项。 */
const gated = (text: string, focus: string, shown: boolean, gate: { focus: string; note: string }): SettingsKeyword =>
  shown ? { text, focus } : { text, ...gate };

const turnOn = (key: string, name: string) => ({ focus: key, note: t("appHostSetTurnOnFirst", { name }) });

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerSheet("proxyRule", ProxyRuleSheet, { hostScoped: true });
  registerSheet("siteCredential", SiteCredentialSheet, { hostScoped: true });
  registerSheet("siteAgent", SiteAgentSheet, { hostScoped: true });
  registerSheet("siteHeaders", SiteHeadersSheet, { hostScoped: true });
  registerSheet("category", CategorySheet, { hostScoped: true });
  registerDownload();
  registerProxy();
  registerSites();
}

function registerDownload(): void {
  registerSettingsPage({
    id: "tasks",
    scope: "host",
    group: "download",
    order: 2,
    title: () => t("setPageTasks"),
    icon: "download",
    keywords: () =>
      supported([
        { text: t("setSilentDownload"), focus: SILENT },
        { text: t("silentDownload"), focus: SILENT },
        { text: t("setSilentAutoCategory"), focus: AUTO_CATEGORY },
        { text: t("setSilentSkipSelection"), focus: SKIP_CHOICES },
        { text: t("mobileDedupSameUrl"), focus: "dedup_same_url" },
        { text: t("setDefaultQueueSetting"), focus: DEFAULT_QUEUE },
        { text: t("setMaxConcurrent"), focus: "max_concurrent_tasks" },
        { text: t("setAutoRetryCount"), focus: "max_auto_retries" },
        gated(t("setAutoRetryDelay"), "auto_retry_delay_secs", settings.number("max_auto_retries") !== 0, {
          focus: "max_auto_retries",
          note: t("appHostSetChangeFirst", { name: t("setAutoRetryCount"), value: t("autoRetryOff") }),
        }),
        { text: t("setMediaOutputContainer"), focus: "media_output_container" },
        ...aliases("m3u8,HLS,MP4,MKV", "media_output_container"),
        { text: t("setUseServerTime"), focus: "use_server_time" },
        { text: t("setHashAfterDownload"), focus: "hash_after_download" },
        gated(
          t("setHashAlgorithm"),
          "hash_algorithm",
          settings.flag("hash_after_download"),
          turnOn("hash_after_download", t("setHashAfterDownload")),
        ),
        { text: t("setCompletedRecordRetention"), focus: "completed_record_retention_days" },
        { text: t("setFileMissingAction"), focus: "file_missing_action" },
        { text: t("setIdleFileScan"), focus: "idle_file_scan" },
      ]),
    component: TasksPage,
  });
  registerSettingsPage({
    id: "files",
    scope: "host",
    group: "download",
    order: 3,
    title: () => t("setPageFiles"),
    icon: "folder",
    keywords: () => [
      { text: t("setDefaultSaveDir"), focus: "default_save_dir" },
      ...aliases(t("appHostSetStorageAliases"), "default_save_dir"),
      { text: t("setRememberLastSaveDir"), focus: "download.remember_last_save_dir" },
      { text: t("setSaveDirHistory"), focus: SAVE_DIR_HISTORY_ENABLED_PREF },
      { text: t("setFileExistsBehavior"), focus: "file_exists_behavior" },
    ],
    component: FilesPage,
  });
  registerSettingsPage({
    id: "categories",
    scope: "host",
    parent: "files",
    order: 1,
    title: () => t("setSubCategories"),
    icon: "tags",
    keywords: () => [{ text: t("autoCategoryDirs") }, ...aliases(t("appHostSetCategoryAliases"))],
    value: () => t("setValueCount", { n: categories(settings).filter((entry) => entry.builtinType !== "all").length }),
    component: CategoriesPage,
  });
  registerSettingsPage({
    id: "speed",
    scope: "host",
    group: "download",
    order: 4,
    title: () => t("setPageSpeed"),
    icon: "gauge",
    keywords: () => [
      { text: t("setSpeedLimit"), focus: "speed_limit_bytes" },
      { text: t("setDefaultThreads"), focus: "default_segments" },
      gated(t("setAutoMaxConnections"), "auto_max_connections", settings.number("default_segments") === 0, {
        focus: "default_segments",
        note: t("appHostSetChooseFirst", { name: t("setDefaultThreads"), value: t("auto") }),
      }),
      { text: t("appHostSetSchedule") },
    ],
    component: SpeedPage,
  });
  registerSettingsPage({
    id: "boost",
    scope: "host",
    parent: "speed",
    order: 1,
    title: () => t("setSubBoost"),
    icon: "zap",
    keywords: () =>
      supported([
        { text: t("setCdnCrowdEnabled"), focus: "cdn_crowd_enabled" },
        { text: t("setCdnMultiEnabled"), focus: "cdn_multi_enabled" },
        gated(
          t("setCdnMaxNodes"),
          "cdn_max_nodes",
          settings.flag("cdn_multi_enabled"),
          turnOn("cdn_multi_enabled", t("setCdnMultiEnabled")),
        ),
        { text: t("setMultiNicEnabled"), focus: "multi_nic_enabled" },
      ]),
    value: () => {
      if (hostHas("cdn_crowd_enabled") && settings.flag("cdn_crowd_enabled")) return t("setSubBoostCdnOn");
      return t(settings.flag("cdn_multi_enabled") ? "setValueOn" : "setValueOff");
    },
    component: BoostPage,
  });
}

function registerProxy(): void {
  registerSettingsPage({
    id: "proxy",
    scope: "host",
    group: "network",
    order: 1,
    title: () => t("setPageNetwork"),
    icon: "network",
    keywords: () => [
      { text: t("setProxySettings"), focus: "proxy_mode" },
      ...aliases(t("appHostSetNetworkAliases"), "proxy_mode"),
    ],
    value: proxyModeName,
    component: ProxyPage,
  });
  registerSettingsPage({
    id: "proxyServer",
    scope: "host",
    parent: "proxy",
    order: 1,
    title: () => t("setSubProxyServer"),
    icon: "network",
    keywords: () => [
      { text: t("proxyType"), focus: "proxy_type" },
      { text: t("proxyHost"), focus: "proxy_host" },
      { text: t("proxyPort"), focus: "proxy_port" },
      { text: t("proxyUsername"), focus: "proxy_username" },
      { text: t("proxyPassword"), focus: "proxy_password" },
      { text: t("setProxyNoList"), focus: "proxy_no_list" },
    ],
    value: proxyServerName,
    component: ProxyServerPage,
  });
  registerSettingsPage({
    id: "proxyRules",
    scope: "host",
    parent: "proxy",
    order: 2,
    title: () => t("appHostSetProxyRules"),
    icon: "waypoints",
    keywords: () => [],
    shown: () => hostHas("proxy_rules"),
    value: proxyRulesValue,
    component: ProxyRulesPage,
  });
  registerSettingsPage({
    id: "proxyProtocols",
    scope: "host",
    parent: "proxy",
    order: 3,
    title: () => t("setSubProxyProtocols"),
    icon: "network",
    keywords: () => supported(PROTOCOLS.map(([focus, name]) => ({ text: `${t("setSubProxyServer")} ${name}`, focus }))),
    shown: hasProtocols,
    value: protocolsValue,
    component: ProxyProtocolsPage,
  });
}

function registerSites(): void {
  registerSettingsPage({
    id: "sites",
    scope: "host",
    group: "network",
    order: 2,
    title: () => t("setPageSites"),
    icon: "globe",
    keywords: () => [
      { text: t("setUserAgent"), focus: "global_user_agent" },
      { text: t("setConnPolicyCache"), focus: "domain_conn_caps" },
    ],
    component: SitesPage,
  });
  registerSettingsPage({
    id: "siteUa",
    scope: "host",
    parent: "sites",
    order: 1,
    title: () => t("setSubSiteUaTitle"),
    icon: "globe",
    keywords: () => [],
    shown: () => hostHas(SITE_USER_AGENT_RULES_KEY),
    value: siteAgentsValue,
    component: SiteAgentsPage,
  });
  registerSettingsPage({
    id: "siteAuth",
    scope: "host",
    parent: "sites",
    order: 2,
    title: () => t("setSubSiteAuth"),
    icon: "key-round",
    keywords: () => aliases(t("appHostSetAuthAliases")),
    component: SiteCredentialsPage,
  });
  registerSettingsPage({
    id: "siteHeaders",
    scope: "host",
    parent: "sites",
    order: 3,
    title: () => t("setSubSiteHeaders"),
    icon: "globe",
    keywords: () => [{ text: "Referer" }],
    shown: () => hostHas(SITE_REQUEST_HEADERS_KEY),
    value: siteHeadersValue,
    component: SiteHeadersPage,
  });
}
