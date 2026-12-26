// 设置条目在哪里：分组名，与搜索结果里「网络 > 代理 > 代理服务器」这样的位置。
import { t } from "../../i18n";
import { type SettingsGroup, type SettingsPageEntry, settingsPage } from "../../shell";
import { hostScope } from "./app/rows";

const GROUPS: Record<SettingsGroup, () => string> = {
  app: () => t("settingsNavApp"),
  download: () => t("settingsNavDownload"),
  network: () => t("settingsNavNetwork"),
  system: () => t("settingsNavSystem"),
};

export const groupTitle = (group: SettingsGroup): string => GROUPS[group]();

/** 从分类到这一页，外层在前。 */
export function pageTrail(entry: SettingsPageEntry): SettingsPageEntry[] {
  const parent = entry.parent === undefined ? undefined : settingsPage(entry.parent);
  return parent === undefined ? [entry] : [...pageTrail(parent), entry];
}

/** 一个搜索结果的位置；结果是页里的一项时包含那一页。存在别的主机上的再写出是哪一台。 */
export function settingPlace(entry: SettingsPageEntry, inPage: boolean): string {
  const trail = pageTrail(entry);
  const group = trail[0]?.group;
  const path = [
    ...(group === undefined ? [] : [groupTitle(group)]),
    ...(inPage ? trail : trail.slice(0, -1)).map((page) => page.title()),
  ].join(" > ");
  const scope = entry.scope === "host" ? hostScope() : undefined;
  return scope === undefined ? path : `${path}\n${scope}`;
}
