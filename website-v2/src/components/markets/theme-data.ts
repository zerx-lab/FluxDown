/**
 * 主题市场数据契约（FluxCloud `CloudThemeDto`）与资源读取。
 * 列表与主题文件原文都经同源代理 `/api/themes/*`（服务端转发 FluxCloud，见 `pages/api/themes/[...path].ts`）。
 */
import type { Lang } from "@/i18n/config";
import { href } from "@/i18n/routing";
import { withBase } from "@/lib/base";
import { parseTheme } from "@/lib/gpui-theme/parse";
import { resolveTheme } from "@/lib/gpui-theme/resolve";
import { colorHex } from "@/lib/gpui-theme/value";
import { safeFileName } from "@/components/theme-builder/tokens";

export interface CloudTheme {
  id: string;
  name: string;
  author: string;
  description: string | null;
  tags: string[];
  revision: number;
  version: string | null;
  contentSha256: string;
  updatedAt: string;
}

export interface ThemeIndex {
  themes: CloudTheme[];
}

/** 列表（`{ themes: CloudTheme[] }`）的同源代理 URL。 */
export function themeIndexUrl(): string {
  return withBase("/api/themes/index.json");
}

/** 主题文件原文的同源代理 URL；带 `revision` 时以 `?rev=` 作缓存键（同 id 内容随修订变化）。 */
export function themeFileUrl(id: string, revision?: number): string {
  const base = withBase(`/api/themes/${id}.json`);
  return revision === undefined ? base : `${base}?rev=${revision}`;
}

/** 主题构建器深链接：编辑器读取 client / cloudTheme / rev 参数并经 /api/themes 拉取导入（rev 作缓存键，避免读到旧修订）。 */
export function themeEditorHref(theme: CloudTheme, lang: Lang): string {
  return `${href("/theme-builder", lang)}?client=gpui&cloudTheme=${encodeURIComponent(theme.id)}&rev=${theme.revision}`;
}

export function filterThemes(themes: CloudTheme[], query: string): CloudTheme[] {
  const q = query.trim().toLowerCase();
  if (!q) return themes;
  return themes.filter(
    (th) =>
      th.name.toLowerCase().includes(q) ||
      th.author.toLowerCase().includes(q) ||
      (th.description ?? "").toLowerCase().includes(q) ||
      th.tags.some((tag) => tag.toLowerCase().includes(q)),
  );
}

/** 拉取主题 JSON 并触发浏览器下载（代理无 Content-Disposition，走 blob）。文件名：<清洗后的 name>.json */
export async function downloadThemeFile(theme: CloudTheme): Promise<void> {
  const res = await fetch(themeFileUrl(theme.id, theme.revision));
  if (!res.ok) throw new Error(String(res.status));
  const blob = await res.blob();
  const a = document.createElement("a");
  a.href = URL.createObjectURL(blob);
  a.download = `${safeFileName(theme.name)}.json`;
  a.click();
  URL.revokeObjectURL(a.href);
}

/** 卡片色板取用的 token（解析后的 GPUI 颜色路径）。 */
export const PALETTE_PATHS = [
  "colors.background",
  "colors.surface",
  "colors.chrome",
  "colors.muted",
  "colors.foreground",
  "colors.mutedForeground",
  "colors.primary",
  "colors.success",
  "colors.warning",
  "colors.destructive",
] as const;

/** 两个模式的色板：按 `PALETTE_PATHS` 顺序的 `#rrggbbaa`，解析不到颜色的 token 为 undefined。 */
export interface ThemePalette {
  dark: (string | undefined)[];
  light: (string | undefined)[];
}

const paletteCache = new Map<string, Promise<ThemePalette>>();

/** 读取主题原文并按 GPUI v2 规则解析（含 `extends` 基底与引用），同一 id + 修订只请求一次。 */
export function loadThemePalette(theme: CloudTheme): Promise<ThemePalette> {
  const key = `${theme.id}:${theme.revision}`;
  let pending = paletteCache.get(key);
  if (!pending) {
    pending = fetch(themeFileUrl(theme.id, theme.revision))
      .then((r) => (r.ok ? r.text() : Promise.reject(new Error(String(r.status)))))
      .then((text) => {
        const parsed = parseTheme(text);
        if (!parsed.ok) throw new Error(parsed.error.message);
        const pick = (mode: "dark" | "light") => {
          const { tokens } = resolveTheme(parsed.document, mode);
          return PALETTE_PATHS.map((path) => {
            const value = tokens.get(path);
            return value?.type === "color" ? colorHex(value.color) : undefined;
          });
        };
        return { dark: pick("dark"), light: pick("light") };
      });
    pending.catch(() => paletteCache.delete(key));
    paletteCache.set(key, pending);
  }
  return pending;
}
