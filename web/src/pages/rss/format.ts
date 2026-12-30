// RSS 页的纯展示逻辑：与 GPUI `crates/rss/src/{view,controller}.rs` 的文案/状态判定逐项对齐。

import { byteUnit, type FileSizeUnits } from '../../lib/fileSizeUnits'
import { previewGuidance, subscriptionFinding } from '../../lib/downloadGuidance'
import type { TFunction } from '../../i18n/types'
import type { RssItemDto, RssSourceDto } from '../../lib/rpc/protocol'
import { LATER_QUEUE_ID, MAIN_QUEUE_ID, RSS_ITEM_STATUS } from '../../lib/rpc/protocol'
import type { SourceSortKey } from './sourceView'
import { BUILTIN_PROVIDER_ID, FOLDER_PROVIDER_ID, isRemoteProvider, normalizeProviderId } from './provider'
import { remoteErrorKey } from '../../lib/remoteError'
import { directoryConfig } from './sourceAddress'

/** 引擎默认抓取间隔（`intervalMinutes = 0` 时）。 */
export const DEFAULT_INTERVAL_MINUTES = 30
/** 引擎默认每轮最多新建任务数（`maxPerFetch = 0` 时）。 */
export const DEFAULT_MAX_PER_FETCH = 20

/** `YYYY-MM-DD HH:mm UTC`；无时间戳返回空串（GPUI `date_text`）。 */
export function dateText(timestamp: number): string {
  if (!Number.isFinite(timestamp) || timestamp <= 0 || timestamp > 253402300799) return ''
  const iso = new Date(timestamp * 1000).toISOString()
  return `${iso.slice(0, 10)} ${iso.slice(11, 16)} UTC`
}

/** 体积展示（1024 进制，1 位小数）；未知返回空串（GPUI `bytes_text`）。 */
export function bytesText(bytes: number, units?: FileSizeUnits): string {
  if (bytes <= 0) return ''
  let size = bytes
  let unit = 0
  for (; unit < 4 && size >= 1024; unit += 1) size /= 1024
  return unit === 0 ? `${bytes} ${byteUnit(unit, units)}` : `${size.toFixed(1)} ${byteUnit(unit, units)}`
}

export function effectiveInterval(source: Pick<RssSourceDto, 'intervalMinutes'>): number {
  return source.intervalMinutes > 0 ? source.intervalMinutes : DEFAULT_INTERVAL_MINUTES
}

/** 「每 N 分钟 / 每 N 小时」（整点小时用小时）。 */
export function intervalLabel(t: TFunction, minutes: number): string {
  return minutes > 0 && minutes % 60 === 0 ? t('rssEveryHours', { n: minutes / 60 }) : t('rssEveryMinutes', { n: minutes })
}

function relativeAge(t: TFunction, timestamp: number, nowSeconds: number): string {
  const age = Math.max(0, nowSeconds - timestamp)
  if (age < 60) return t('rssJustNow')
  if (age < 3600) return t('rssMinutesAgo', { n: Math.floor(age / 60) })
  if (age < 86_400) return t('rssHoursAgo', { n: Math.floor(age / 3600) })
  return t('rssDaysAgo', { n: Math.floor(age / 86_400) })
}

type SourceFailure = Pick<RssSourceDto, 'providerId' | 'lastError' | 'healthCode'>

export function sourceError(t: TFunction, source: SourceFailure, guidance = false) {
  const provider = normalizeProviderId(source.providerId)
  if (isRemoteProvider(provider)) return t(remoteErrorKey(source.lastError) ?? 'remoteErrorUnknown')
  if (provider === FOLDER_PROVIDER_ID) return t(remoteErrorKey(source.lastError) ?? 'rssDirectoryFailed')
  if (!guidance || provider !== BUILTIN_PROVIDER_ID) return t('rssEmptyError')
  const { code, value, guide } = previewGuidance(subscriptionFinding(source.healthCode ?? ''))
  const reason = code === 'feedUnknown' ? t('rssEmptyError')
    : code === 'feedLimit' ? t('rssHealthLimit')
    : t(`downloadDiag_${code}`, value === undefined ? undefined : { value })
  return `${reason} ${t(`guideStep_${guide}`)}`
}

export function sourceHealthLine(t: TFunction, source: Pick<RssSourceDto, 'lastFetchAt' | 'lastSuccessAt' | 'failCount'>) {
  const attempt = dateText(source.lastFetchAt)
  const success = dateText(source.lastSuccessAt)
  return [
    attempt ? t('rssLastAttempt', { when: attempt }) : t('rssNeverAttempted'),
    success ? t('rssLastSuccess', { when: success }) : t('rssNeverSucceeded'),
    t('rssFailedTimes', { n: source.failCount }),
  ].join(' · ')
}

/** 订阅源状态行：可选修改时间 · 间隔 · 抓取状态 · 自动下载/收集模式。 */
export function sourceStatusLine(
  t: TFunction,
  source: RssSourceDto,
  refreshing: boolean,
  nowSeconds: number,
  sourceSort?: SourceSortKey,
): string {
  const parts: string[] = []
  if (sourceSort === 'updatedAt') {
    parts.push(
      source.updatedAt > 0
        ? t('rssUpdatedAt', { when: relativeAge(t, source.updatedAt, nowSeconds) })
        : t('rssUpdatedNever'),
    )
  }
  if (!source.enabled) parts.unshift(t('rssSourceDisabled'))
  else if (source.providerId === FOLDER_PROVIDER_ID && directoryConfig(source)?.watch) parts.push(t('rssWatch'))
  else parts.push(t('rssEveryMinutes', { n: effectiveInterval(source) }))
  if (refreshing) {
    parts.push(t('rssRefreshing'))
  } else if (source.lastError !== '') {
    if (sourceSort === 'lastFetchAt' && source.lastFetchAt > 0) {
      parts.push(t('rssLastFetch', { when: relativeAge(t, source.lastFetchAt, nowSeconds) }))
    }
    parts.push(t('rssFailedTimes', { n: source.failCount }), sourceError(t, source))
  } else if (source.lastSuccessAt > 0) {
    parts.push(t('rssLastFetch', { when: relativeAge(t, source.lastSuccessAt, nowSeconds) }))
  } else {
    parts.push(t('rssNeverFetched'))
  }
  if (source.enabled) parts.push(t(source.autoDownload ? 'rssAutoDownloadOn' : 'rssCollectMode'))
  return parts.join(' · ')
}

/** 关联任务的紧凑状态：`status * 2 + (fileMissing ? 1 : 0)`。 */
export type LinkedTaskStates = Readonly<Record<string, number>>

export function encodeTaskState(status: number, fileMissing: boolean): number {
  return status * 2 + (fileMissing ? 1 : 0)
}

/** 任务表仍在载入：关联任务是否存在未知（不能判定为「已删除」）。 */
export const TASK_STATE_UNKNOWN = -1

/** 条目状态徽标文案键（GPUI `status_key`）：已建任务以真实任务状态为准。 */
export function itemStatusKey(item: RssItemDto, tasks: LinkedTaskStates): string {
  const sameTorrent = item.status === RSS_ITEM_STATUS.ignored && item.reason === 'duplicate_torrent'
  return sameTorrent ? 'rssStatusDuplicateTorrent' : commonStatusKey(item, tasks)
}

/** 同上，种子去重的只写「已忽略」。移动端的商店版不提种子，用这一个。 */
export function commonStatusKey(item: RssItemDto, tasks: LinkedTaskStates): string {
  switch (item.status) {
    case RSS_ITEM_STATUS.downloaded: {
      const state = item.taskId === '' ? undefined : tasks[item.taskId]
      if (state === undefined) return 'rssTaskMissing'
      if (state === TASK_STATE_UNKNOWN) return 'rssTaskCreated'
      const status = Math.floor(state / 2)
      const missing = state % 2 === 1
      switch (status) {
        case 0:
          return 'statusPending'
        case 1:
          return 'statusDownloading'
        case 2:
          return 'statusPaused'
        case 3:
          return missing ? 'statusIncomplete' : 'statusCompleted'
        case 4:
          return 'statusError'
        case 5:
          return 'statusPreparing'
        default:
          return 'rssTaskCreated'
      }
    }
    case RSS_ITEM_STATUS.ignored:
      if (item.reason === 'task_removed') return 'rssStatusTaskRemoved'
      return 'rssStatusIgnored'
    case RSS_ITEM_STATUS.filtered:
      return 'rssStatusFiltered'
    case RSS_ITEM_STATUS.duplicateEpisode:
      return 'rssStatusDuplicate'
    case RSS_ITEM_STATUS.seeded:
      return 'rssStatusHistory'
    default:
      return 'rssStatusNew'
  }
}

/**
 * 可见条目下标（GPUI `visible_indices`）：标题包含（小写）→ 无发布时间的沉底 →
 * 按发布时间排序 → 稳定回退到原顺序。
 */
export function visibleIndices(items: readonly RssItemDto[], query: string, oldestFirst: boolean): number[] {
  const needle = query.trim().toLowerCase()
  const indices: number[] = []
  items.forEach((item, index) => {
    if (item.title.toLowerCase().includes(needle)) indices.push(index)
  })
  return indices.sort((ai, bi) => {
    const a = items[ai]
    const b = items[bi]
    if (!a || !b) return 0
    const missing = Number(a.pubDate <= 0) - Number(b.pubDate <= 0)
    if (missing !== 0) return missing
    const date = oldestFirst ? a.pubDate - b.pubDate : b.pubDate - a.pubDate
    return date !== 0 ? date : ai - bi
  })
}

/** 队列显示名：内置主队列 / 稍后队列走 i18n，其余用自定义名称。 */
export function queueLabel(t: TFunction, queueId: string, name: string): string {
  if (queueId === MAIN_QUEUE_ID) return t('mainQueue')
  if (queueId === LATER_QUEUE_ID) return t('laterQueue')
  return name !== '' ? name : queueId
}
