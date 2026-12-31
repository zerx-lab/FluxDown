/**
 * 站点主题:浅色 / 深色 / 新年。新年主题 = 深色底 + `<html data-skin="newyear">` 红金 token 与首屏烟花。
 *
 * 新年期间(NEW_YEAR_UNTIL 之前)所有人默认新年主题,包括以前选过浅色 / 深色的访客;期间手动切换过
 * (SEASON_KEY 记下本季)则以选择为准。过期后恢复原来的选择或跟随系统,手动选中的新年主题一直有效。
 *
 * Layout.astro 的首帧内联脚本无法 import,判定逻辑与 `resolveTheme` 一致,常量由 define:vars 传入。
 */
export type SiteTheme = "light" | "dark" | "newyear";

export const THEME_KEY = "fluxdown-theme";
export const SEASON_KEY = "fluxdown-theme-season";
export const SEASON = "2027";
/** 北京时间 2027-01-03 结束 */
export const NEW_YEAR_UNTIL = Date.parse("2027-01-04T00:00:00+08:00");

export function resolveTheme(stored: string | null, season: string | null, now: number, prefersLight: boolean): SiteTheme {
  if (now < NEW_YEAR_UNTIL && season !== SEASON) return "newyear";
  if (stored === "light" || stored === "dark" || stored === "newyear") return stored;
  return prefersLight ? "light" : "dark";
}

/** 移动端浏览器工具栏的颜色，取页面底色；新年主题用深色底 */
export const TOOLBAR_COLOR = { light: "#f8f9fa", dark: "#0d0e11" } as const;

/** 切换按钮的循环顺序 */
export const NEXT_THEME: Record<SiteTheme, SiteTheme> = { newyear: "dark", dark: "light", light: "newyear" };

export function currentTheme(root: HTMLElement): SiteTheme {
  if (root.dataset.skin === "newyear") return "newyear";
  return root.dataset.theme === "light" ? "light" : "dark";
}

export function setRootTheme(root: HTMLElement, theme: SiteTheme) {
  root.dataset.theme = theme === "light" ? "light" : "dark";
  if (theme === "newyear") root.dataset.skin = "newyear";
  else delete root.dataset.skin;
}
