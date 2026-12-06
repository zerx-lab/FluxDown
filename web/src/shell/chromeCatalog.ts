// Web 外壳条目目录：id / 默认区域 / 可放置的区域族。
// 默认区域与 GPUI 目录一致（顺序即目录顺序）；文本类条目（速度 / 剩余空间）放不进 48px 活动栏。
// id 与 GPUI 共用（GPUI 另有 `shutdown`，Web 没有；离线下载 `offline` 在 Web 页面实现前只在 GPUI，接入时放 railTop、`rss` 之后）。
// `fixed` 条目（下载 / 设置）可移动但不能隐藏，保证主入口始终可达；插件条目可隐藏。

import type { ChromeItemSpec } from './chromeLayout'

export const CHROME_CATALOG: readonly ChromeItemSpec[] = [
  { id: 'downloads', defaultZone: 'railTop', families: ['rail', 'title', 'status'], fixed: true },
  { id: 'rss', defaultZone: 'railTop', families: ['rail', 'title', 'status'] },
  { id: 'webhooks', defaultZone: 'railTop', families: ['rail', 'title', 'status'] },
  { id: 'account', defaultZone: 'railBottom', families: ['rail', 'title'] },
  { id: 'settings', defaultZone: 'railBottom', families: ['rail', 'title', 'status'], fixed: true },
  { id: 'downloadSpeed', defaultZone: 'statusLeading', families: ['title', 'status'] },
  { id: 'uploadSpeed', defaultZone: 'statusLeading', families: ['title', 'status'] },
  { id: 'pauseAll', defaultZone: 'titleLeading', families: ['rail', 'title', 'status'] },
  { id: 'resumeAll', defaultZone: 'titleLeading', families: ['rail', 'title', 'status'] },
  { id: 'retryFailed', defaultZone: 'titleLeading', families: ['rail', 'title', 'status'] },
  { id: 'downloadLimit', defaultZone: 'statusTrailing', families: ['rail', 'title', 'status'] },
  { id: 'uploadLimit', defaultZone: 'statusTrailing', families: ['rail', 'title', 'status'] },
  { id: 'proxy', defaultZone: 'statusTrailing', families: ['rail', 'title', 'status'] },
  // 剩余空间默认隐藏（状态栏右侧留给版本条目），可在自定义布局里显示。
  { id: 'diskFree', defaultZone: 'statusTrailing', families: ['title', 'status'], defaultHidden: true },
  // AI 助手入口（非路由，开关窗口右侧全高面板）：默认状态栏右侧，紧挨版本条目之前；显示与否另受偏好 `ui.show_activity_assistant` 控制。
  { id: 'assistantPanel', defaultZone: 'statusTrailing', families: ['rail', 'title', 'status'] },
  // 版本号（有更新时兼作更新入口）：默认状态栏最右；文字条目，放不进活动栏。
  { id: 'appVersion', defaultZone: 'statusTrailing', families: ['title', 'status'] },
]

/** 小部件条目的文案键（路由 / 账户条目沿用 `ACTIVITY_ENTRIES` 的 `labelKey`）；编辑态拖动手柄的名称提示用。 */
export const WIDGET_LABEL_KEY: Readonly<Record<string, string>> = {
  downloadSpeed: 'chromeWidgetDownloadSpeed',
  uploadSpeed: 'chromeWidgetUploadSpeed',
  pauseAll: 'pauseAll',
  resumeAll: 'resumeAll',
  retryFailed: 'retryFailed',
  downloadLimit: 'speedLimitTitle',
  uploadLimit: 'uploadLimit',
  proxy: 'statusBarProxyLabel',
  diskFree: 'chromeWidgetDiskFree',
  appVersion: 'chromeWidgetVersion',
}

// ── 动态条目（插件活动页）：与 GPUI `ShellView::set_dynamic_routes` 同 id（`plugin:<identity>:<viewId>`）、同默认位置（railTop）──

type CatalogListener = () => void

let pluginSpecs: readonly ChromeItemSpec[] = []
let catalog: readonly ChromeItemSpec[] = CHROME_CATALOG
const catalogListeners = new Set<CatalogListener>()

/** 当前目录（静态条目 + 插件条目）；内容变化时引用才变。 */
export function getChromeCatalog(): readonly ChromeItemSpec[] {
  return catalog
}

/** 设置插件条目（全量替换）；id 序列不变时不触发更新。 */
export function setPluginChromeSpecs(specs: readonly ChromeItemSpec[]): void {
  if (specs.length === pluginSpecs.length && specs.every((spec, index) => spec.id === pluginSpecs[index]?.id)) return
  pluginSpecs = specs
  catalog = [...CHROME_CATALOG, ...specs]
  for (const listener of catalogListeners) listener()
}

export function subscribeChromeCatalog(listener: CatalogListener): () => void {
  catalogListeners.add(listener)
  return () => {
    catalogListeners.delete(listener)
  }
}
