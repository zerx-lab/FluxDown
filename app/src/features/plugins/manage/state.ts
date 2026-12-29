// 插件页面共用的判断：主机上的插件表、每个插件此刻的状态与图标。
import type { PluginDto } from "../../../shared/protocol";
import { hasPendingConsent, pluginGlyphKind, type PluginGlyphKind } from "../../../shared/plugins";
import type { PageHost } from "../../../shell";
import type { IconName, StatusTone } from "../../../ui";

const NONE: readonly PluginDto[] = [];

/** 页面所属主机上装着的插件；在绑定里读取。 */
export const installedPlugins = (data: PageHost["data"]): readonly PluginDto[] => data.daemonField("plugins") ?? NONE;

export const findPlugin = (data: PageHost["data"], identity: string): PluginDto | undefined =>
  installedPlugins(data).find((plugin) => plugin.identity === identity);

/** 插件要运行页面脚本的网站。 */
export const pageScriptSites = (plugin: PluginDto): string[] =>
  plugin.contributions.pageScripts.flatMap((script) => script.matches);

export type PluginState = "consent" | "failed" | "revoked" | "tripped" | "disabled" | "running";

export function pluginState(plugin: PluginDto): PluginState {
  if (plugin.loadStatus === "Failed") return "failed";
  if (plugin.disabledReason === "Revoked") return "revoked";
  if (hasPendingConsent(plugin)) return "consent";
  if (plugin.disabledReason === "CircuitBreaker") return "tripped";
  return plugin.enabled ? "running" : "disabled";
}

export const STATE_LABELS = {
  consent: "pluginDisabledConsentRequired",
  failed: "pluginLoadStatusFailed",
  revoked: "pluginDisabledRevoked",
  tripped: "pluginDisabledCircuitBreaker",
  disabled: "pluginDisabledManual",
  running: "pluginLoadStatusLoaded",
} as const satisfies Record<PluginState, string>;

export const STATE_TONES: Readonly<Record<PluginState, StatusTone>> = {
  consent: "warning",
  failed: "error",
  revoked: "error",
  tripped: "error",
  disabled: "idle",
  running: "success",
};

const GLYPHS: Readonly<Record<PluginGlyphKind, IconName>> = {
  dev: "code",
  archive: "folder",
  music: "music",
  cloud: "cloud",
  video: "film",
  image: "image",
  package: "package-2",
};

export const pluginIcon = (plugin: PluginDto): IconName =>
  GLYPHS[pluginGlyphKind(plugin.name, plugin.description, [], plugin.permissions, plugin.devMode)];

/** 名称为空时用标识；换行与连续空白收成一个空格，标题与行里只占它该占的位置。 */
export const pluginName = (plugin: Pick<PluginDto, "name" | "identity">): string =>
  plugin.name.replace(/\s+/g, " ").trim() || plugin.identity;
