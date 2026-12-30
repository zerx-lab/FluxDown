// 订阅编辑表单的纯规则（GPUI `crates/rss/src/editor.rs`）：初值、验证请求、保存校验与 wire 输入。

import { MAIN_QUEUE_ID } from '../../lib/rpc/protocol'
import type { RssSourceDto, RssSourceInput, RssValidateRequest } from '../../lib/rpc/protocol'
import { formatSize, parseSize } from './filter'
import type { RssFilterRule } from './filter'
import { DEFAULT_INTERVAL_MINUTES, DEFAULT_MAX_PER_FETCH, effectiveInterval } from './format'
import { BUILTIN_PROVIDER_ID, normalizeProviderId, validateProviderConfig } from './provider'

const INTERVALS = [10, 30, 60, 120, 360, 720, 1440]

export type SourceFormTab = 'basic' | 'filter' | 'advanced'

export interface SourceForm {
  providerId: string
  providerConfig: string
  name: string
  url: string
  saveDir: string
  include: string
  exclude: string
  sizeMin: string
  sizeMax: string
  cookies: string
  userAgent: string
  proxyUrl: string
  maxPerFetch: string
  interval: number
  queueId: string
  enabled: boolean
  autoDownload: boolean
  startPaused: boolean
  useRegex: boolean
  smartEpisode: boolean
  sendReferer: boolean
  notifyOnDownload: boolean
}

/** 表单初值；`null` = 新建。 */
export function initialSourceForm(source: RssSourceDto | null): SourceForm {
  return {
    providerId: normalizeProviderId(source?.providerId ?? ''),
    providerConfig: source?.providerConfig ?? '',
    name: source?.name ?? '',
    url: source?.url ?? '',
    saveDir: source?.saveDir ?? '',
    include: source?.includePattern ?? '',
    exclude: source?.excludePattern ?? '',
    sizeMin: source ? formatSize(source.sizeMinBytes) : '',
    sizeMax: source ? formatSize(source.sizeMaxBytes) : '',
    cookies: source?.cookies ?? '',
    userAgent: source?.userAgent ?? '',
    proxyUrl: source?.proxyUrl ?? '',
    maxPerFetch: String(source && source.maxPerFetch > 0 ? source.maxPerFetch : DEFAULT_MAX_PER_FETCH),
    interval: source ? effectiveInterval(source) : DEFAULT_INTERVAL_MINUTES,
    queueId: source && source.queueId !== '' ? source.queueId : MAIN_QUEUE_ID,
    enabled: source?.enabled ?? true,
    autoDownload: source?.autoDownload ?? true,
    startPaused: source?.startPaused ?? false,
    useRegex: source?.useRegex ?? false,
    smartEpisode: source?.smartEpisode ?? false,
    sendReferer: source?.sendReferer ?? true,
    notifyOnDownload: source?.notifyOnDownload ?? true,
  }
}

/** 抓取间隔选项（分钟）；当前值不在预设里时追加在末尾。 */
export function intervalChoices(current: number): readonly number[] {
  return INTERVALS.includes(current) ? INTERVALS : [...INTERVALS, current]
}

/** 表单 → `daemon.rss.validate` 参数。 */
export function validateRequestOf(form: SourceForm): RssValidateRequest {
  return {
    providerId: form.providerId,
    providerConfig: form.providerId === BUILTIN_PROVIDER_ID ? '' : form.providerConfig.trim(),
    url: form.url.trim(),
    cookies: form.cookies.trim(),
    userAgent: form.userAgent.trim(),
    proxyUrl: form.proxyUrl.trim(),
  }
}

/** 验证结果绑定其请求参数：任一字段变化即失效。 */
export function sameValidateRequest(a: RssValidateRequest, b: RssValidateRequest): boolean {
  return (
    a.providerId === b.providerId &&
    a.providerConfig === b.providerConfig &&
    a.url === b.url &&
    a.cookies === b.cookies &&
    a.userAgent === b.userAgent &&
    a.proxyUrl === b.proxyUrl
  )
}

/** 发起验证 / 保存前的请求检查（都在「基本」页）；合法返回 null，否则为文案键。 */
export function validateRequestIssue(request: RssValidateRequest): string | null {
  if (request.url === '') return 'rssFeedRequired'
  if (request.providerId !== BUILTIN_PROVIDER_ID && validateProviderConfig(request.providerConfig ?? '') === null) {
    return 'rssProviderConfigInvalid'
  }
  return null
}

/** 空体积 = 不限（0）；非法返回 null。 */
function sizeField(text: string): number | null {
  return text.trim() === '' ? 0 : parseSize(text)
}

/** 抓取上限：1..=100 的整数。 */
function fetchLimit(text: string): number | null {
  const trimmed = text.trim()
  if (!/^\d+$/.test(trimmed)) return null
  const value = Number(trimmed)
  return value >= 1 && value <= 100 ? value : null
}

/** 过滤预览用的规则；非法体积按不限处理。 */
export function filterRuleOf(
  form: Pick<SourceForm, 'include' | 'exclude' | 'useRegex' | 'smartEpisode' | 'sizeMin' | 'sizeMax'>,
): RssFilterRule {
  return {
    include: form.include,
    exclude: form.exclude,
    useRegex: form.useRegex,
    smartEpisode: form.smartEpisode,
    sizeMinBytes: sizeField(form.sizeMin) ?? 0,
    sizeMaxBytes: sizeField(form.sizeMax) ?? 0,
  }
}

export type SourceInputResult = { ok: true; input: RssSourceInput } | { ok: false; tab: SourceFormTab; key: string }

/** 与来源类型无关的保存字段：校验并归一过滤、抓取与任务选项。 */
export function sourceSettings(form: SourceForm) {
  const min = sizeField(form.sizeMin)
  const max = sizeField(form.sizeMax)
  if (min === null || max === null) return { ok: false, tab: 'filter', key: 'rssInvalidNumber' } as const
  if (min > 0 && max > 0 && max < min) return { ok: false, tab: 'filter', key: 'rssInvalidSizeRange' } as const
  const limit = fetchLimit(form.maxPerFetch)
  if (limit === null) return { ok: false, tab: 'advanced', key: 'rssInvalidNumber' } as const
  return {
    ok: true,
    fields: {
      enabled: form.enabled,
      autoDownload: form.autoDownload,
      startPaused: form.startPaused,
      intervalMinutes: form.interval,
      queueId: form.queueId,
      saveDir: form.saveDir.trim(),
      includePattern: form.include.trim(),
      excludePattern: form.exclude.trim(),
      useRegex: form.useRegex,
      smartEpisode: form.smartEpisode,
      sizeMinBytes: min,
      sizeMaxBytes: max,
      maxPerFetch: limit,
      sendReferer: form.sendReferer,
      notifyOnDownload: form.notifyOnDownload,
    },
  } as const
}

/**
 * 保存校验并生成 wire 输入；失败给出所在页与文案键。
 * `validatedTitle`：与当前表单一致的验证结果里的订阅标题，未验证为 null。新建必须先验证，
 * 名称留空时用该标题；编辑时名称留空交给引擎。`source` 的只读运行态字段原样带回。
 */
export function buildSourceInput(form: SourceForm, source: RssSourceDto | null, validatedTitle: string | null): SourceInputResult {
  const fail = (tab: SourceFormTab, key: string): SourceInputResult => ({ ok: false, tab, key })
  const request = validateRequestOf(form)
  const issue = validateRequestIssue(request)
  if (issue !== null) return fail('basic', issue)
  if (source === null && validatedTitle === null) return fail('basic', 'rssValidateBeforeSave')
  const settings = sourceSettings(form)
  if (!settings.ok) return fail(settings.tab, settings.key)
  const name = form.name.trim() !== '' ? form.name.trim() : source !== null ? '' : (validatedTitle ?? '')
  return {
    ok: true,
    input: {
      ...(source ?? {}),
      ...settings.fields,
      providerId: request.providerId ?? BUILTIN_PROVIDER_ID,
      providerConfig: request.providerConfig ?? '',
      url: request.url,
      name,
      cookies: request.cookies ?? '',
      userAgent: request.userAgent ?? '',
      proxyUrl: request.proxyUrl ?? '',
    },
  }
}
