// RSS 订阅列表的筛选、排序与本地偏好（对齐 GPUI `crates/rss/src/source_view.rs`）。

import type { RssSourceDto } from '../../lib/rpc'
import { sourceDisplayName } from './filter'

export type SourceSortKey = 'manual' | 'name' | 'updatedAt' | 'lastFetchAt' | 'unreadCount'
export type SourceSortDir = 'asc' | 'desc'
export type SourceStatusFilter = 'all' | 'unread' | 'failing' | 'disabled'

export interface RssViewPrefs {
  sourceSort: SourceSortKey
  sourceSortDir: SourceSortDir
  itemsOldestFirst: boolean
}

export const RSS_VIEW_PREFS_STORAGE_KEY = 'fluxdown.web.rss.viewPrefs'

export const SOURCE_SORT_OPTIONS: readonly { key: SourceSortKey; labelKey: string }[] = [
  { key: 'manual', labelKey: 'rssSourceSortManual' },
  { key: 'name', labelKey: 'rssSourceSortName' },
  { key: 'updatedAt', labelKey: 'rssSourceSortUpdated' },
  { key: 'lastFetchAt', labelKey: 'rssSourceSortLastFetch' },
  { key: 'unreadCount', labelKey: 'rssSourceSortUnread' },
]

export const SOURCE_FILTER_OPTIONS: readonly { key: SourceStatusFilter; labelKey: string }[] = [
  { key: 'all', labelKey: 'rssSourceFilterAll' },
  { key: 'unread', labelKey: 'rssSourceFilterUnread' },
  { key: 'failing', labelKey: 'rssSourceFilterFailing' },
  { key: 'disabled', labelKey: 'rssSourceFilterDisabled' },
]

export function defaultSortDir(sort: SourceSortKey): SourceSortDir {
  return sort === 'manual' || sort === 'name' ? 'asc' : 'desc'
}

export function supportsSortDir(sort: SourceSortKey): boolean {
  return sort !== 'manual'
}

export function sourceSortLabelKey(sort: SourceSortKey): string {
  return SOURCE_SORT_OPTIONS.find((item) => item.key === sort)?.labelKey ?? 'rssSourceSortManual'
}

export function sourceFilterLabelKey(filter: SourceStatusFilter): string {
  return SOURCE_FILTER_OPTIONS.find((item) => item.key === filter)?.labelKey ?? 'rssSourceFilterAll'
}

function matchesStatus(source: RssSourceDto, filter: SourceStatusFilter): boolean {
  switch (filter) {
    case 'all':
      return true
    case 'unread':
      return source.unreadCount > 0
    case 'failing':
      return source.lastError !== ''
    case 'disabled':
      return !source.enabled
  }
}

function applyDir(diff: number, dir: SourceSortDir): number {
  return dir === 'asc' ? diff : -diff
}

/** 时间戳比较：`<= 0`（从未/未记录）始终沉底。 */
function compareTimestamp(a: number, b: number, dir: SourceSortDir): number {
  const aMissing = a <= 0 ? 1 : 0
  const bMissing = b <= 0 ? 1 : 0
  if (aMissing !== bMissing) return aMissing - bMissing
  return applyDir(a - b, dir)
}

/** 按状态筛选、关键词（匹配 `name` 与 `url`）与排序规则返回可见订阅列表。 */
export function visibleSources(
  sources: readonly RssSourceDto[],
  query: string,
  filter: SourceStatusFilter,
  sort: SourceSortKey,
  dir: SourceSortDir,
): RssSourceDto[] {
  const needle = query.trim().toLowerCase()
  const filtered = sources
    .map((source, index) => ({ source, index }))
    .filter(({ source }) => {
      if (!matchesStatus(source, filter)) return false
      if (needle === '') return true
      return source.name.toLowerCase().includes(needle) || source.url.toLowerCase().includes(needle)
    })

  if (sort === 'manual') {
    return filtered.map((entry) => entry.source)
  }

  filtered.sort((a, b) => {
    let diff = 0
    switch (sort) {
      case 'name': {
        const left = sourceDisplayName(a.source).toLowerCase()
        const right = sourceDisplayName(b.source).toLowerCase()
        diff = applyDir(left < right ? -1 : left > right ? 1 : 0, dir)
        break
      }
      case 'updatedAt':
        diff = compareTimestamp(a.source.updatedAt ?? 0, b.source.updatedAt ?? 0, dir)
        break
      case 'lastFetchAt':
        diff = compareTimestamp(a.source.lastFetchAt, b.source.lastFetchAt, dir)
        break
      case 'unreadCount':
        diff = applyDir(a.source.unreadCount - b.source.unreadCount, dir)
        break
    }
    return diff !== 0 ? diff : a.index - b.index
  })

  return filtered.map((entry) => entry.source)
}

export const DEFAULT_RSS_VIEW_PREFS: RssViewPrefs = {
  sourceSort: 'manual',
  sourceSortDir: 'asc',
  itemsOldestFirst: false,
}

export function parseRssViewPrefs(raw: unknown): RssViewPrefs {
  if (!raw || typeof raw !== 'object') return DEFAULT_RSS_VIEW_PREFS
  const obj = raw as Record<string, unknown>
  const sortRaw = obj.sourceSort
  const sourceSort: SourceSortKey =
    sortRaw === 'name' || sortRaw === 'updatedAt' || sortRaw === 'lastFetchAt' || sortRaw === 'unreadCount'
      ? sortRaw
      : 'manual'
  const dirRaw = obj.sourceSortDir
  const sourceSortDir: SourceSortDir =
    dirRaw === 'asc' || dirRaw === 'desc' ? dirRaw : defaultSortDir(sourceSort)
  const itemsOldestFirst = typeof obj.itemsOldestFirst === 'boolean' ? obj.itemsOldestFirst : false
  return { sourceSort, sourceSortDir, itemsOldestFirst }
}

export function readRssViewPrefs(): RssViewPrefs {
  try {
    const raw = window.localStorage.getItem(RSS_VIEW_PREFS_STORAGE_KEY)
    if (!raw) return DEFAULT_RSS_VIEW_PREFS
    return parseRssViewPrefs(JSON.parse(raw))
  } catch {
    return DEFAULT_RSS_VIEW_PREFS
  }
}

export function writeRssViewPrefs(prefs: RssViewPrefs): void {
  try {
    window.localStorage.setItem(RSS_VIEW_PREFS_STORAGE_KEY, JSON.stringify(prefs))
  } catch {
    // 无痕模式或存储配额满时忽略。
  }
}
