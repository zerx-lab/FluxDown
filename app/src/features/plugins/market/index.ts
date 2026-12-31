// 插件市场、站点默认插件与外部组件：「插件」页的子页，以及市场条目的详情与授权面板。
import { t } from "../../../i18n";
import { registerNewTaskNotice, registerSettingsPage, registerSheet } from "../../../shell";
import { AudioNotice } from "./AudioNotice";
import { ComponentsPage } from "./ComponentsPage";
import { EntrySheet } from "./EntrySheet";
import { MarketPage } from "./MarketPage";
import { SitesPage } from "./SitesPage";

declare module "../../../shell/routes" {
  interface Sheets {
    /** 市场条目的详情；`confirm` 直接进入更新的授权确认。 */
    marketPlugin: { pluginId: string; private: boolean; step: "detail" | "confirm" };
  }
}

export function register(): void {
  registerNewTaskNotice(AudioNotice);
  registerSheet("marketPlugin", EntrySheet, { hostScoped: true });
  registerSettingsPage({
    id: "pluginMarket",
    parent: "plugins",
    scope: "host",
    order: 1,
    title: () => t("marketSectionTitle"),
    icon: "package-open",
    keywords: () => [{ text: t("marketSectionDesc") }],
    component: MarketPage,
  });
  registerSettingsPage({
    id: "pluginSites",
    parent: "plugins",
    scope: "host",
    order: 2,
    title: () => t("pluginSiteDefaultsTitle"),
    icon: "globe",
    keywords: () => [{ text: t("pluginHubSites") }],
    component: SitesPage,
  });
  registerSettingsPage({
    id: "pluginComponents",
    parent: "plugins",
    scope: "host",
    order: 3,
    title: () => t("appPluginComponentsTitle"),
    icon: "box",
    keywords: () => [{ text: "FFmpeg" }, { text: "yt-dlp" }],
    component: ComponentsPage,
  });
}