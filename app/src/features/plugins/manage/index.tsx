// 已安装插件的管理：设置 > 系统 >「插件」与操作记录子页、插件页（路由 `plugin`）与授权面板。
// 市场、站点默认插件与外部组件三个子页由 `../market` 登记。
import { native } from "../../../bridge";
import { t } from "../../../i18n";
import { registerRoute, registerSettingsPage, registerSheet } from "../../../shell";
import { hosts } from "../../../store";
import { AuditPage } from "./AuditPage";
import { ConsentSheet } from "./ConsentSheet";
import { PluginRoute } from "./PluginPage";
import { PluginsPage } from "./PluginsPage";

declare module "../../../shell/routes" {
  interface Routes {
    /** 一个已安装插件的页面。 */
    plugin: { identity: string };
  }
  interface Sheets {
    /** 授权已安装插件请求的全部能力。 */
    pluginConsent: { identity: string };
  }
}

export function register(): void {
  // 主机已经移除，它的插件在这部手机上留下的包与界面存储跟着删；清理失败不影响移除。
  hosts.onRemoved((hostId) => void native.plugins.forget({ scopes: [hostId] }).catch(() => undefined));
  registerRoute("plugin", PluginRoute);
  registerSheet("pluginConsent", ConsentSheet, { hostScoped: true });
  registerSettingsPage({
    id: "plugins",
    scope: "host",
    group: "system",
    order: 0,
    title: () => t("settingsCatPlugins"),
    icon: "package-2",
    keywords: () => [{ text: t("pluginSectionInstalled") }],
    component: PluginsPage,
  });
  registerSettingsPage({
    id: "pluginAudit",
    parent: "plugins",
    scope: "host",
    order: 4,
    title: () => t("pluginActivityTitle"),
    icon: "history",
    keywords: () => [{ text: t("pluginAuditTitle") }],
    component: AuditPage,
  });
}
