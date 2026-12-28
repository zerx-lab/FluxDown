// Web 外壳的插件活动栏条目；其余贡献点推导见 `contributionsCore.ts`（与移动端共用）。

import { Sparkles } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import type { PluginDto } from '../../lib/rpc'
import type { ChromeItemSpec } from '../../shell/chromeLayout'
import { activityViews, pluginRouteId } from './contributionsCore'

export * from './contributionsCore'

/** 与 GPUI `RAIL_TITLE` 族一致：可放活动栏 / 标题栏，不放状态栏。 */
const RAIL_TITLE_FAMILIES: ChromeItemSpec['families'] = ['rail', 'title']

// ── 活动栏 ──

export interface PluginActivityEntry {
  /** `plugin:<identity>:<viewId>`。 */
  id: string
  /** 原文标签（非 i18n 键）。 */
  label: string
  /** 插件未声明图标时的默认图标。 */
  icon: LucideIcon
  /** 插件声明的图标：可直接用于 CSS `mask-image` 的 `url(...)`；未声明为 null。 */
  iconMask: string | null
  /** 所属插件展示名（设置页「界面入口」副标题用）。 */
  pluginName: string
  identity: string
  viewId: string
}

const SVG_NAMESPACE = 'http://www.w3.org/2000/svg'

/**
 * 插件 SVG 图标 → CSS `mask-image` 值。浏览器以图片解析 data URL 时要求根元素带 SVG 命名空间
 * （GPUI 渲染器不要求），缺失时补上；图片上下文不执行脚本、不加载外部资源。
 */
export function svgMaskUrl(svg: string): string {
  const normalized = svg.replace(/<svg\b[^>]*>/i, (tag) => (/\sxmlns\s*=/i.test(tag) ? tag : `${tag.slice(0, 4)} xmlns="${SVG_NAMESPACE}"${tag.slice(4)}`))
  return `url("data:image/svg+xml;charset=utf-8,${encodeURIComponent(normalized)}")`
}

export function deriveActivityEntries(plugins: readonly PluginDto[]): PluginActivityEntry[] {
  return activityViews(plugins).map(({ identity, pluginName, view }) => ({
    id: pluginRouteId(identity, view.id),
    label: view.title,
    icon: Sparkles,
    iconMask: view.iconSvg === undefined ? null : svgMaskUrl(view.iconSvg),
    pluginName,
    identity,
    viewId: view.id,
  }))
}

export function deriveChromeSpecs(entries: readonly PluginActivityEntry[]): ChromeItemSpec[] {
  return entries.map((entry) => ({ id: entry.id, defaultZone: 'railTop', families: RAIL_TITLE_FAMILIES }))
}

/** 当前路径是否是该插件页（路径段为 `encodeURIComponent` 后的 identity / viewId）。 */
export function isPluginEntryActive(entry: PluginActivityEntry, pathname: string): boolean {
  const match = /^\/plugins\/([^/]+)\/([^/]+)\/?$/.exec(pathname)
  if (!match) return false
  try {
    return decodeURIComponent(match[1] ?? '') === entry.identity && decodeURIComponent(match[2] ?? '') === entry.viewId
  } catch {
    return false
  }
}
