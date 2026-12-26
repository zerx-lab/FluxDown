// 现在用不了的设置页：写明原因；另一页能满足同样需要时指过去。首页、父页、两处搜索与打开的页用同一套规则。
import type { Routes, SettingsPageEntry } from "../../shell";

export interface Unavailable {
  /** 原因；`instead` 给了提示时，后面一行写明什么时候改用那一页。 */
  reason: string;
  /** 可以改去的那一页。 */
  instead?: SettingsPageEntry;
  /** 打开那一页的参数。 */
  opens?: Routes["settings"];
}

/** 能用时为 null。`find` 按 id 找此刻会出现的页；那一页没有出现，或自己也不能用时，不指过去。 */
export function unavailable(
  entry: SettingsPageEntry,
  find: (id: string) => SettingsPageEntry | undefined,
): Unavailable | null {
  const reason = entry.available?.() ?? null;
  if (reason === null) return null;
  const instead = entry.instead?.() ?? null;
  const target = instead === null ? undefined : find(instead.page);
  if (instead === null || target === undefined || (target.available?.() ?? null) !== null) return { reason };
  const { page, focus, hint } = instead;
  return {
    reason: hint === undefined ? reason : `${reason}\n${hint(target.title())}`,
    instead: target,
    opens: focus === undefined ? { page } : { page, focus },
  };
}
