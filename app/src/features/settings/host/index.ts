// 当前主机的下载设置。
import { t } from "../../../i18n";
import { SAVE_DIR_HISTORY_ENABLED_PREF } from "../../../shared/files";
import { PROXY_RULES_KEY, SITE_REQUEST_HEADERS_KEY, SITE_USER_AGENT_RULES_KEY } from "../../../shared/settings";
import { registerRoute, registerSettingsPage, registerSheet, type SettingsKeyword } from "../../../shell";
import { settings } from "../../../store";
import { CategoriesPage, CategorySheet } from "./CategoriesPage";
import { DownloadPage } from "./DownloadPage";
import { hostHas } from "./hostKeys";
import { NetworkPage, PROTOCOLS, proxyModeName } from "./NetworkPage";
import { ProxyRuleSheet, ProxyRulesPage } from "./ProxyRules";
import { SiteCredentialSheet, SiteCredentialsPage } from "./SiteCredentials";
import { SiteHeadersSheet } from "./SiteHeaders";
import { StoragePage } from "./StoragePage";
import { SiteAgentSheet, UserAgentPage } from "./UserAgentPage";

declare module "../../../shell/routes" {
  interface Routes {
    proxyRules: Record<never, never>;
    siteCredentials: Record<never, never>;
  }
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
  registerRoute("proxyRules", ProxyRulesPage);
  registerRoute("siteCredentials", SiteCredentialsPage);
  registerSheet("proxyRule", ProxyRuleSheet, { hostScoped: true });
  registerSheet("siteCredential", SiteCredentialSheet, { hostScoped: true });
  registerSheet("siteAgent", SiteAgentSheet, { hostScoped: true });
  registerSheet("siteHeaders", SiteHeadersSheet, { hostScoped: true });
  registerSheet("category", CategorySheet, { hostScoped: true });

  registerSettingsPage({
    id: "download",
    scope: "host",
    group: "download",
    order: 1,
    title: () => t("settingsCatDownload"),
    icon: "download",
    keywords: () =>
      supported([
        { text: t("maxConcurrent"), focus: "max_concurrent_tasks" },
        { text: t("speedLimit"), focus: "speed_limit_bytes" },
        { text: t("defaultThreads"), focus: "default_segments" },
        gated(t("autoMaxConnections"), "auto_max_connections", settings.number("default_segments") === 0, {
          focus: "default_segments",
          note: t("appHostSetChooseFirst", { name: t("defaultThreads"), value: t("auto") }),
        }),
        { text: t("connPolicyCache"), focus: "domain_conn_caps" },
        { text: t("autoRetryCount"), focus: "max_auto_retries" },
        gated(t("autoRetryDelay"), "auto_retry_delay_secs", settings.number("max_auto_retries") !== 0, {
          focus: "max_auto_retries",
          note: t("appHostSetChangeFirst", { name: t("autoRetryCount"), value: t("autoRetryOff") }),
        }),
        { text: t("autoResumeOnStart"), focus: "auto_resume_on_start" },
        { text: t("fileExistsBehavior"), focus: "file_exists_behavior" },
        { text: t("mobileDedupSameUrl"), focus: "dedup_same_url" },
        { text: t("mediaOutputContainer"), focus: "media_output_container" },
        ...aliases("m3u8,HLS,MP4,MKV", "media_output_container"),
        { text: t("useServerTime"), focus: "use_server_time" },
        { text: t("hashAfterDownload"), focus: "hash_after_download" },
        gated(
          t("hashAlgorithm"),
          "hash_algorithm",
          settings.flag("hash_after_download"),
          turnOn("hash_after_download", t("hashAfterDownload")),
        ),
        { text: t("completedRecordRetention"), focus: "completed_record_retention_days" },
        { text: t("fileMissingAction"), focus: "file_missing_action" },
        { text: t("idleFileScan"), focus: "idle_file_scan" },
      ]),
    component: DownloadPage,
  });
  registerSettingsPage({
    id: "storage",
    scope: "host",
    group: "download",
    order: 2,
    title: () => t("settingsGroupSaveLocation"),
    icon: "folder",
    keywords: () => [
      { text: t("defaultSaveDir"), focus: "default_save_dir" },
      { text: t("rememberLastSaveDir"), focus: "download.remember_last_save_dir" },
      { text: t("saveDirHistory"), focus: SAVE_DIR_HISTORY_ENABLED_PREF },
      { text: t("appHostSetCategoryFolders"), focus: "category_dirs" },
      ...aliases(t("appHostSetStorageAliases"), "default_save_dir"),
    ],
    component: StoragePage,
  });
  registerSettingsPage({
    id: "network",
    scope: "host",
    group: "network",
    order: 1,
    title: () => t("appHostSetNetwork"),
    icon: "network",
    keywords: () =>
      supported([
        { text: t("proxySettings"), focus: "proxy_mode" },
        ...aliases(t("appHostSetNetworkAliases"), "proxy_mode"),
        { text: t("proxyType"), focus: "proxy_type" },
        { text: t("proxyHost"), focus: "proxy_host" },
        { text: t("proxyPort"), focus: "proxy_port" },
        { text: t("proxyUsername"), focus: "proxy_username" },
        { text: t("proxyPassword"), focus: "proxy_password" },
        { text: t("proxyNoList"), focus: "proxy_no_list" },
        { text: t("appHostSetProxyRules"), focus: PROXY_RULES_KEY },
        { text: t("settingsSiteAuthTitle"), focus: "site_auth" },
        ...PROTOCOLS.map(([focus, name]) => ({ text: `${t("appHostSetPerProtocol")} ${name}`, focus })),
        { text: t("cdnCrowdEnabled"), focus: "cdn_crowd_enabled" },
        { text: t("cdnMultiEnabled"), focus: "cdn_multi_enabled" },
        gated(
          t("cdnMaxNodes"),
          "cdn_max_nodes",
          settings.flag("cdn_multi_enabled"),
          turnOn("cdn_multi_enabled", t("cdnMultiEnabled")),
        ),
        { text: t("multiNicEnabled"), focus: "multi_nic_enabled" },
      ]),
    value: proxyModeName,
    component: NetworkPage,
  });
  registerSettingsPage({
    id: "userAgent",
    scope: "host",
    group: "network",
    order: 2,
    title: () => t("appHostSetIdentity"),
    icon: "globe",
    keywords: () =>
      supported([
        { text: "User-Agent", focus: "global_user_agent" },
        { text: t("siteUserAgentRules"), focus: SITE_USER_AGENT_RULES_KEY },
        { text: t("siteRequestHeadersTitle"), focus: SITE_REQUEST_HEADERS_KEY },
        { text: "Referer", focus: SITE_REQUEST_HEADERS_KEY },
      ]),
    component: UserAgentPage,
  });
  registerSettingsPage({
    id: "categories",
    scope: "host",
    group: "download",
    order: 3,
    title: () => t("appHostSetCategories"),
    icon: "tags",
    keywords: () => [{ text: t("autoCategoryDirs") }, ...aliases(t("appHostSetCategoryAliases"))],
    component: CategoriesPage,
  });
}
