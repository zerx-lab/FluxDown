// 对已安装插件的动作：启停、授权、卸载，以及之后的解析冲突提醒。命令发往打开页面时的那台主机。
import { untracked } from "nsh";
import { LOCAL_HOST_ID, native } from "../../../bridge";
import { t, translate } from "../../../i18n";
import type { PluginDto, PluginSiteDefaultDto } from "../../../shared/protocol";
import { conflictNotice } from "../../../shared/plugins";
import { confirm, type PageHost, router, toast } from "../../../shell";
import { pluginFailureText } from "./errors";
import { phonePageScripts } from "./phoneScripts";
import { pluginName } from "./state";

/** 解析重叠的说明。手机上的默认插件在插件页里选，不在插件列表上方。 */
export const phoneConflictNotice = (
  plugins: readonly PluginDto[],
  defaults: readonly PluginSiteDefaultDto[],
  identity: string,
): string | null =>
  conflictNotice(plugins, defaults, identity, (key, params) =>
    translate(key === "pluginResolverConflictNoticeSites" ? "appPluginConflictNoticeSites" : key, params),
  );

/** 启用或授权后有多个插件能处理同一链接时提醒一次。读不到不提醒：插件页里还列着冲突。 */
async function noticeConflicts(host: PageHost, identity: string): Promise<void> {
  try {
    const { plugin } = host.rpc.daemon;
    const [plugins, defaults] = await Promise.all([plugin.list(), plugin.siteDefaults()]);
    const message = phoneConflictNotice(plugins, defaults, identity);
    if (message === null) return;
    toast.show({
      tone: "neutral",
      text: `${t("pluginResolverConflictsHeading")}\n${message}`,
      action: { label: t("appPluginOpenPage"), onPress: () => router.push({ name: "plugin", identity }) },
    });
  } catch {
    // 只是提醒，不为它另报一次错。
  }
}

/** 启停；失败抛出，由调用处写在那一行。 */
export async function setPluginEnabled(host: PageHost, identity: string, enabled: boolean): Promise<void> {
  await host.rpc.daemon.plugin.setEnabled({ identity, enabled });
  if (enabled) void noticeConflicts(host, identity);
}

/** 授权插件请求的全部能力；失败抛出。 */
export async function grantConsent(host: PageHost, plugin: PluginDto): Promise<void> {
  const { identity, permissions, networkHosts } = plugin;
  await host.rpc.daemon.plugin.consent({ identity, permissions, networkHosts });
  void noticeConflicts(host, identity);
}

/** 确认后卸载，并删掉这部手机上归它的界面存储。返回是否卸载了。 */
export async function uninstallPlugin(host: PageHost, plugin: PluginDto): Promise<boolean> {
  const name = pluginName(plugin);
  const hostName = untracked(() => host.name());
  const answer = await confirm({
    title: t("appPluginUninstallTitle", { host: hostName, name }),
    message: t("appPluginUninstallMessage", { host: hostName }),
    actions: [{ id: "uninstall", label: t("pluginUninstallTooltip"), destructive: true }],
  });
  if (answer === null) return false;
  const { identity } = plugin;
  try {
    await host.rpc.daemon.plugin.uninstall({ identity });
  } catch (error) {
    toast.show({ tone: "error", text: t("pluginOpUninstallFailed", { message: pluginFailureText(error, hostName) }) });
    return false;
  }
  // 插件已经不在主机上；清理手机上的缓存失败不影响结果。
  void native.plugins.forget({ scopes: [`${host.hostId}/${identity}`] }).catch(() => undefined);
  if (host.hostId === LOCAL_HOST_ID) void phonePageScripts()?.forget(identity).catch(() => undefined);
  toast.show({ text: t("pluginOpUninstallSuccess") });
  return true;
}
