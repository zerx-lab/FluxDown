// `svg(path)` / `image(path)` 的路径：宿主图标走打包表，网址原样，其余相对插件目录。
import { FLUXDOWN_ICONS, KIT_ICONS, SVG_HEAD } from "./icons.gen";

const cache = new Map<string, string>();

/** 网页宿主可设置插件资源的基址；缺省时相对路径交给页面解析。 */
const base = (): string => (globalThis as { __fluxdownAssetBase?: string }).__fluxdownAssetBase ?? "";

export function resolveAsset(path: string): string {
  if (/^(data|https?|blob):/i.test(path)) return path;
  const match = /^(icons|fluxdown\/ui-icons)\/([\w-]+)\.svg$/.exec(path);
  if (match) {
    const found = cache.get(path);
    if (found) return found;
    const body = (match[1] === "icons" ? KIT_ICONS : FLUXDOWN_ICONS)[match[2]!];
    if (body !== undefined) {
      const svg = body.startsWith("<svg") ? body : `${SVG_HEAD}${body}</svg>`;
      // currentColor 在图片里解析为黑色；着色由 tintColor 覆盖整张图。
      const url = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
      cache.set(path, url);
      return url;
    }
  }
  return base() + path.replace(/^\.?\//, "");
}
