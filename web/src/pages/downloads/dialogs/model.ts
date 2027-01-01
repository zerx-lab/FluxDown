// 「新建下载」表单的纯模型：链接解析、代理 / UA / 线程预设与请求构建。
// 与 crates/downloads/src/model/new_download.rs 的桌面端规则保持同步。

import { emptyHints, joinContinuations, parseCommand, rustTrim, startsWithLink } from './aria2c'
import type { ParsedInput, RequestHints } from './aria2c'
import type { CaptureResolveParams, CategoryRouteDto, CreateTaskItem, CreateTaskRequest, DaemonPreflightCreateParams, DaemonPreflightCreateResult, PendingCaptureDto } from '../../../lib/rpc/protocol'
import { isExpectedHash } from '../../../lib/fileHash'
import { MAX_TASK_SEGMENTS } from '../../../lib/threadsRisk'
import { routeBaseDir } from '../../../lib/categoryRoute'
import { LOCAL_TARGET } from './target'

/** 一条解析出的下载条目（aria2 风格：URL + 可选 `out=` / `checksum=` 选项行）。 */
export interface UrlEntry {
  url: string
  fileName: string
  checksum: string
  /** Tracks a capture-generated URL and its optional out= while both remain untouched. */
  hintTransactionId?: string
}

interface CapturePrefill {
  transactionId: string
  hasOutput: boolean
}

const entry = (url: string): UrlEntry => ({ url, fileName: '', checksum: '' })

/** ASCII 小写（保持字符索引与原串一致）。 */
function asciiLower(text: string): string {
  return text.replace(/[A-Z]/g, (c) => c.toLowerCase())
}

/** 外部捕获 → 条目：捕获文件名与链接路径末段（百分号解码后）逐字相同时省略 `out=`。 */
export function captureEntry(url: string, fileName: string, transactionId?: string): UrlEntry {
  const name = fileName.trim()
  const segment = urlFileSegment(url)
  const redundant = segment !== null && (segment === name || safeDecode(segment) === name)
  const item = { url, fileName: redundant ? '' : name, checksum: '' }
  return transactionId ? { ...item, hintTransactionId: transactionId } : item
}

/** UTF-8 百分号解码；非法序列返回 null（调用方保留原文）。 */
function safeDecode(segment: string): string | null {
  try {
    return decodeURIComponent(segment)
  } catch {
    return null
  }
}

/** `scheme://host/a/b.zip?x#y` → `b.zip`；无路径或以 `/` 结尾时为 null。 */
function urlFileSegment(url: string): string | null {
  const schemeAt = url.indexOf('://')
  if (schemeAt < 0) return null
  let rest = url.slice(schemeAt + 3)
  const cut = rest.search(/[?#]/)
  if (cut >= 0) rest = rest.slice(0, cut)
  const slash = rest.indexOf('/')
  if (slash < 0) return null
  const segment = rest.slice(slash).split('/').pop() ?? ''
  return segment === '' ? null : segment
}

export function batchExportRow(entry: UrlEntry) {
  const fields = /^ed2k:\/\/\|file\|[^|]+\|(\+?[0-9]+)\|([0-9a-f]{32})(?:\||$)/i.exec(entry.url)
  const size = Number(fields?.[1])
  // The engine's eD2k ceiling is below Number.MAX_SAFE_INTEGER.
  const knownSize = size <= 0x40_0000_0000 &&
    (size !== 0 || fields?.[2]?.toLowerCase() === '31d6cfe0d16ae931b73c59d7e0c089c0')
  return { name: entry.fileName || linkEntryName(entry.url), url: entry.url, originUrl: '', sizeBytes: knownSize ? size : null }
}

function linkEntryName(url: string): string {
  if (/^magnet:\?/i.test(url)) {
    const raw = url.slice(8).split('#', 1)[0]?.split('&').find((part) => part.startsWith('dn='))?.slice(3)
    return decodedMetadataName(raw)
  }
  if (/^ed2k:\/\/\|file\|/i.test(url)) {
    return decodedMetadataName(url.split('|', 3)[2])
  }
  const segment = /^(https?|ftp):\/\//i.test(url) ? urlFileSegment(url) : null
  return segment === null ? '' : safeDecode(segment) ?? segment
}

function decodedMetadataName(raw: string | undefined): string {
  if (raw === undefined) return ''
  const name = safeDecode(raw) ?? raw
  return rustTrim(name) === '' ? '' : name
}

/** The displayed suggestion and the explicit request override have separate lifetimes. */
export function recordingFileName(draft: string | null) {
  const override = draft?.trim() ?? ''
  const name = override || 'live.flv'
  return {
    value: draft ?? name,
    override,
    output: /\.flv$/i.test(name) ? name : `${name}.flv`,
  }
}

export function downloadFileName(
  entries: readonly UrlEntry[],
  draft: string | null,
  captureName: string,
  probe: { url: string; fileName: string } | null,
): { value: string; override: string } {
  if (entries.length !== 1) return { value: draft ?? '', override: '' }
  if (draft !== null) return { value: draft, override: draft.trim() }
  const entry = entries[0]
  const suggestion = entry.fileName || captureName || (probe?.url === entry.url ? probe.fileName : '') || linkEntryName(entry.url)
  return { value: suggestion, override: '' }
}

/** A browser suggestion belongs to one transaction, unlike a manually entered rename. */
export type RenameDraft = string | { transactionId: string; fileName: string } | null

export function activeRename(draft: RenameDraft, capture?: Pick<PendingCaptureDto, 'transactionId'>): string | null {
  if (draft === null || typeof draft === 'string') return draft
  return draft.transactionId === capture?.transactionId ? draft.fileName : null
}

// Script endpoints and numeric version fragments are not evidence of the downloaded type.
function referenceExtension(name: string): string {
  const base = rustTrim(name).split(/[/\\]/).pop() ?? ''
  const suffix = /\.[a-zA-Z0-9]{1,10}$/.exec(base)
  if (!suffix || !suffix.index || !/[a-zA-Z]/.test(suffix[0])) return ''
  if (/^\.(?:php|asp|aspx|jsp|jspx|cgi|pl|do|action|html|htm|shtml)$/i.test(suffix[0])) return ''
  const start = suffix.index
  return start > 4 && asciiLower(base.slice(start - 4, start)) === '.tar' ? base.slice(start - 4) : suffix[0]
}

type NameSuggestion = { label: 'downloadNameFromLinkText' | 'downloadNameFromPageTitle'; fileName: string; extension: string }

export function captureNameSuggestions(
  capture: Pick<PendingCaptureDto, 'fileName' | 'url' | 'nameHints' | 'plainGet'> | undefined,
  anonymousProbe?: string,
): NameSuggestion[] {
  if (!capture?.nameHints) return []
  let extension = referenceExtension(capture.fileName)
  // Without positive evidence of equivalent requests, an anonymous URL can refer to a different file.
  if (!extension && capture.plainGet && anonymousProbe !== undefined) {
    extension = referenceExtension(anonymousProbe) || referenceExtension(safeDecode(urlFileSegment(capture.url) ?? '') ?? '')
  }
  const suggestions: NameSuggestion[] = []
  const candidates = [
    ['downloadNameFromLinkText', capture.nameHints.linkText],
    ['downloadNameFromPageTitle', capture.nameHints.pageTitle],
  ] as const
  for (const [label, candidate] of candidates) {
    if (!candidate) continue
    const stem = rustTrim(candidate.replace(/[\p{Cc}\p{Bidi_Control}]/gu, '')).replace(/[/\\:*?"<>|]/g, '_')
    if (/^[.\p{White_Space}]*$/u.test(stem)) continue
    const fileName = extension && asciiLower(stem.slice(-extension.length)) !== asciiLower(extension) ? stem + extension : stem
    if (suggestions.some((item) => item.fileName === fileName)) continue
    suggestions.push({ label, fileName, extension: extension ? fileName.slice(-extension.length) : referenceExtension(fileName) })
  }
  return suggestions
}

/** Match capture.resolve name precedence. An anonymous probe does not identify a captured response. */
export function preflightFileName(
  entry: UrlEntry | undefined, rename: string, capturedName: string | undefined, probeName: string,
): Pick<DaemonPreflightCreateParams, 'fileName' | 'nameHint'> {
  if (!entry) return { fileName: '' }
  const fileName = rename || entry.fileName
  if (capturedName === undefined) return { fileName: fileName || probeName }
  return explicitCaptureName(entry, fileName, rename)
    ? { fileName, nameHint: capturedName }
    : { fileName: capturedName }
}

/** Keep recording URLs out of every debounced lookup, including filename and credential probes. */
export function draftLookups(entries: readonly UrlEntry[], recordFlv: boolean, inspectLocal: boolean, explicitFileName: string) {
  const single = !recordFlv && entries.length === 1 ? entries[0].url : ''
  const http = single && isHttpUrl(single) ? single : ''
  return {
    probeUrl: inspectLocal && !explicitFileName ? http : '',
    preflightUrl: inspectLocal ? single : '',
    siteUrl: http,
  }
}

/** Advisory lookups are only available on the server the web UI controls. */
export function draftPreflight({
  visible, target, url, fileName, saveDir, offeredDir, route, nameHint, captured = false,
}: {
  visible: boolean
  target: string
  url: string
  fileName: string
  saveDir: string
  offeredDir: string
  route: CategoryRouteDto | null
  nameHint?: string
  captured?: boolean
}): DaemonPreflightCreateParams | null {
  if (!visible || target !== LOCAL_TARGET || !(isHttpUrl(url) || asciiLower(url.slice(0, 6)) === 'ftp://')) return null
  // The agent owns the route snapshot for each capture. Auto can change its destination.
  if (captured && route) return { url, fileName: '', saveDir: '' }
  const base = route ? routeBaseDir(route, saveDir, offeredDir) : saveDir.trim()
  return {
    url, fileName: base ? fileName : '', saveDir: base,
    ...(base && fileName && nameHint && { nameHint }),
    ...(route && { categoryRoute: route }),
  }
}

export async function checkDraftPreflight(
  params: DaemonPreflightCreateParams,
  check: (params: DaemonPreflightCreateParams) => Promise<DaemonPreflightCreateResult>,
  signal: AbortSignal,
  publish: (result: DaemonPreflightCreateResult) => void,
): Promise<void> {
  // An older host may not implement the advisory RPC.
  const result = await check(params).catch(() => null)
  if (result && !signal.aborted) publish(result)
}

const LEADING_URL = /^(?:https?|ftp|thunder):\/\/\S+/i
const INLINE_URL = /(?:https?|ftp|thunder):\/\/\S+/i

/** 手动输入的行首链接 `head` 延伸到完整。查询串里未编码的空格属于链接本身（`a.zip?n=aaa bbb`），
 *  到行尾或下一个链接之前为止；没有查询串时，空白之后的内容是附注。 */
function manualUrl(line: string, head: string): string {
  if (!head.includes('?')) return head
  const rest = line.slice(head.length)
  const next = rest.search(/\s(?:https?|ftp|thunder):\/\//i)
  return (head + (next < 0 ? rest : rest.slice(0, next))).trimEnd()
}

function trimUrlTail(url: string): string {
  const trimmed = url.replace(/[.,;:!?()[\]{}]+$/, '')
  // Keep the closing bracket of a filename range even when it is followed by prose punctuation.
  return url[trimmed.length] === ']' && /\[[0-9]+-[0-9]+$/.test(trimmed) ? `${trimmed}]` : trimmed
}

/** 零宽字符与 BOM（U+200B/C/D、U+2060、U+FEFF）：不可见且不属于链接，解析前剔除。 */
const INVISIBLE = /[\u200B\u200C\u200D\u2060\uFEFF]/g

/**
 * 解析多行文本为下载条目。
 * - 原始行以空格 / Tab 开头且不以链接开头 = 选项行，附着到上一条（`out=` / `checksum=`）；
 *   以链接开头的缩进行（从网页 / 聊天复制常带前导空白）按普通行解析；
 * - 零宽字符与 BOM 先整体剔除；
 * - `#` 开头为注释，空行跳过；
 * - 独占一行的 40 位十六进制 BT 哈希补全为磁力链接；
 * - 手动输入的完整 URL 原样保留；混合文本中含 `magnet:?` / `ed2k://` 时从该位置截取到行尾；
 * - 其余行：`loose` 时取行内首个 http(s)/ftp/thunder 链接并去掉尾部标点（TXT 导入），否则要求链接位于行首。
 *   `thunder://` 原样保留，由引擎建任务时解出真实地址。
 */
export function parseEntries(text: string, loose: boolean): UrlEntry[] {
  return parseInput(text, loose).entries
}

/**
 * `parseEntries` 的完整结果：条目 + 首条 aria2c 命令带出的请求信息（#299，见 `aria2c.ts`）。
 * 行首为 `aria2c` 的命令（先合并其续行）按 shell 规则切词，提取链接 / `-o` / `--checksum`；
 * 其余行的行为不变。
 */
export function parseInput(text: string, loose: boolean): ParsedInput {
  return parseLines(text, loose)
}

function parseLines(text: string, loose: boolean, manualEntries?: Set<UrlEntry>, prefills?: ReadonlyMap<number, CapturePrefill>): ParsedInput {
  const joined = joinContinuations(text.replace(INVISIBLE, ''), !!prefills?.size)
  const entries: UrlEntry[] = []
  let hints: RequestHints | null = null
  let current: UrlEntry | null = null
  for (const [row, line] of joined.split('\n').entries()) {
    const trimmed = line.trim()
    const bareBtih = isExpectedHash('sha1', trimmed)
    if ((line.startsWith(' ') || line.startsWith('\t')) && !bareBtih && !startsWithLink(rustTrim(line))) {
      if (!current) continue
      if (trimmed.startsWith('out=')) {
        current.fileName = trimmed.slice(4)
        const prefill = prefills?.get(row - 1)
        if (!prefill?.hasOutput || prefill.transactionId !== current.hintTransactionId) delete current.hintTransactionId
      } else if (trimmed.startsWith('checksum=')) current.checksum = trimmed.slice(9)
      continue
    }
    if (trimmed === '' || trimmed.startsWith('#')) continue
    if (current) entries.push(current)
    current = null
    const command = parseCommand(rustTrim(line))
    if (command) {
      const produced = command.entries
      if (produced.length > 0 && hints === null) hints = command.hints
      current = produced.pop() ?? null
      entries.push(...produced)
      continue
    }
    // A nested scheme in the query of a complete URL is not a separate link.
    const leading = loose ? undefined : LEADING_URL.exec(trimmed)?.[0]
    const lower = leading === trimmed ? '' : asciiLower(trimmed)
    const magnet = lower.indexOf('magnet:?')
    const ed2k = lower.indexOf('ed2k://')
    if (bareBtih) {
      current = entry(`magnet:?xt=urn:btih:${trimmed}`)
    } else if (magnet >= 0) {
      current = entry(trimmed.slice(magnet))
    } else if (ed2k >= 0) {
      current = entry(trimmed.slice(ed2k))
    } else if (loose) {
      const found = INLINE_URL.exec(trimmed)
      if (found) {
        const url = trimUrlTail(found[0])
        if (url !== '') current = entry(url)
      }
    } else if (leading) {
      current = entry(manualUrl(trimmed, leading))
      manualEntries?.add(current)
    }
    const prefill = prefills?.get(row)
    if (current && prefill) current.hintTransactionId = prefill.transactionId
  }
  if (current) entries.push(current)
  return { entries, hints: hints ?? emptyHints() }
}

export const URL_RANGE_LIMIT = 1000

export interface ManualInput extends ParsedInput {
  rangeCount: number
  rangeLimitExceeded: boolean
  rangePreview: { first: string; last: string } | null
}

/** Recording is one literal URL, never a command, options block or expandable filename. */
export function parseFlvInput(text: string): ManualInput {
  const url = text.trim()
  const valid = /^https?:\/\/[^/?#\\]/i.test(url) && !/[\s\p{Cc}\\]/u.test(url) && URL.canParse(url)
  return {
    entries: valid ? [entry(url)] : [],
    hints: emptyHints(),
    rangeCount: 0,
    rangeLimitExceeded: false,
    rangePreview: null,
  }
}

/** Expand one decimal range in each manually entered HTTP(S) filename, without rewriting the URL. */
export function parseManualInput(text: string, literalUrls?: ReadonlySet<string>, prefills?: ReadonlyMap<number, CapturePrefill>): ManualInput {
  const manualEntries = new Set<UrlEntry>()
  const parsed = parseLines(text, false, manualEntries, prefills)
  const entries: UrlEntry[] = []
  const seen = new Set<string>()
  const append = (item: UrlEntry) => {
    if (seen.has(item.url)) return
    seen.add(item.url)
    entries.push(item)
  }
  let rangeCount = 0
  let firstRangeUrl: string | undefined
  let lastRangeUrl: string | undefined
  for (const item of parsed.entries) {
    const filename = manualEntries.has(item) && !literalUrls?.has(item.url) && isHttpUrl(item.url)
      ? urlFileSegment(item.url)
      : null
    const range = filename?.match(/^([^[\]]*)\[([0-9]+)-([0-9]+)\]([^[\]]*)$/)
    if (filename === null || !range) {
      append(item)
      continue
    }
    const start = BigInt(range[2])
    const end = BigInt(range[3])
    if (start > end) {
      append(item)
      continue
    }
    const count = end - start + 1n
    if (count > BigInt(URL_RANGE_LIMIT - rangeCount)) {
      // An oversized range blocks the entire form, including ordinary URLs.
      return { ...parsed, entries: [], rangeCount: 0, rangeLimitExceeded: true, rangePreview: null }
    }
    const pathEnd = item.url.search(/[?#]/)
    const filenameEnd = pathEnd < 0 ? item.url.length : pathEnd
    const prefix = item.url.slice(0, filenameEnd - filename.length) + range[1]
    const suffix = range[4] + item.url.slice(filenameEnd)
    const width = range[2].length
    rangeCount += Number(count)
    for (let value = start; value <= end; value += 1n) {
      // A singleton keeps its item options; a series cannot share a filename or digest.
      const url = `${prefix}${String(value).padStart(width, '0')}${suffix}`
      append(count === 1n ? { ...item, url } : entry(url))
      firstRangeUrl ??= url
      lastRangeUrl = url
    }
  }
  const rangePreview = firstRangeUrl !== undefined && lastRangeUrl !== undefined
    ? { first: firstRangeUrl, last: lastRangeUrl }
    : null
  return { ...parsed, entries, rangeCount, rangeLimitExceeded: false, rangePreview }
}

/** 条目 → aria2 风格文本（含 `out=` / `checksum=` 选项行）。 */
export function entryToText(item: UrlEntry): string {
  let text = item.url
  if (item.fileName !== '') text += `\n  out=${item.fileName}`
  if (item.checksum !== '') text += `\n  checksum=${item.checksum}`
  return text
}

export interface UrlDraft {
  text: string
  literalUrls: ReadonlySet<string>
  prefills?: ReadonlyMap<number, CapturePrefill>
}

export function parseUrlDraft(draft: UrlDraft, captures: readonly Pick<PendingCaptureDto, 'transactionId' | 'url' | 'fileName'>[]): ManualInput {
  const parsed = parseManualInput(draft.text, draft.literalUrls, draft.prefills)
  if (!draft.prefills?.size || !captures.length) return parsed
  // Duplicate captures share one entry, even if the original name needed no out=.
  const pending = new Map<string, typeof captures[number]>()
  for (const capture of captures) if (!pending.has(capture.url)) pending.set(capture.url, capture)
  for (const item of parsed.entries) {
    if (!item.hintTransactionId) continue
    const current = pending.get(item.url)
    if (current) {
      item.hintTransactionId = current.transactionId
      item.fileName = current.fileName.trim()
    }
  }
  return parsed
}

/** Preserve capture prefills only when their URL and optional out= both survive the edit. */
export function editUrlDraft(draft: UrlDraft, text: string, caret: number, inserted: string | null): UrlDraft {
  let literalUrls = draft.literalUrls
  if (literalUrls.size) {
    const present = new Set(parseEntries(text, false).map((item) => item.url))
    literalUrls = new Set([...literalUrls].filter((url) => present.has(url)))
  }
  if (!draft.prefills?.size) return { text, literalUrls }
  const before = draft.text.split('\n')
  const after = text.split('\n')
  const start = Math.max(0, caret - (inserted?.length ?? 0))
  let first = 0
  let offset = 0
  while (first < before.length && before[first] === after[first] &&
    (offset + before[first].length < start || (offset + before[first].length === start && text !== draft.text))) {
    offset += before[first].length + 1
    first++
  }
  const shift = after.length - before.length
  let last = before.length
  offset = text.length
  while (last > first && before[last - 1] === after[last - 1 + shift] && offset - before[last - 1].length >= caret) {
    offset -= before[--last].length + 1
  }
  const prefills = new Map<number, CapturePrefill>()
  for (const [row, prefill] of draft.prefills) {
    if (row + Number(prefill.hasOutput) < first) prefills.set(row, prefill)
    else if (row >= last) prefills.set(row + shift, prefill)
  }
  return { text, literalUrls, prefills }
}

/** Remove whole captured URL rows without rewriting surviving commands or expanding ranges.
 * The caller also excludes retired URLs when parsing, for URLs inside a range or mixed command. */
export function removeDraftUrls(draft: UrlDraft, urls: ReadonlySet<string>): UrlDraft {
  let removed = false
  let droppingOptions = false
  const prefills = draft.prefills?.size ? new Map<number, CapturePrefill>() : undefined
  let keptRows = 0
  const kept = joinContinuations(draft.text, !!prefills).split('\n').filter((line, row) => {
    const clean = line.replace(INVISIBLE, '')
    const trimmed = clean.trim()
    if (trimmed !== '' && !trimmed.startsWith('#')) {
      if (!/^[ \t]/.test(clean) || startsWithLink(rustTrim(clean)) || isExpectedHash('sha1', trimmed)) {
        const head = LEADING_URL.exec(trimmed)?.[0]
        const url = head && manualUrl(trimmed, head)
        const command = url ? null : parseCommand(rustTrim(clean))
        droppingOptions = url ? urls.has(url) : Boolean(command?.entries.length &&
          command.entries.every((entry) => urls.has(entry.url)))
        removed ||= droppingOptions
      }
      if (droppingOptions) return false
    }
    const prefill = draft.prefills?.get(row)
    if (prefill) prefills?.set(keptRows, prefill)
    keptRows++
    return true
  })
  if (!removed) return draft
  return {
    text: kept.join('\n'),
    literalUrls: new Set([...draft.literalUrls].filter((url) => !urls.has(url))),
    prefills,
  }
}

/** Only newly inserted entries become literal; a skipped duplicate does not change a manual range. */
export function appendLiteralEntries(draft: UrlDraft, entries: Iterable<UrlEntry>): UrlDraft {
  let literalUrls: Set<string> | undefined
  const seen = new Set(parseEntries(draft.text, false).map((item) => item.url))
  let text = draft.text.replace(/\s+$/, '')
  let prefills: Map<number, CapturePrefill> | undefined
  let row = -1
  for (const item of entries) {
    if (seen.has(item.url)) continue
    seen.add(item.url)
    if (item.url.includes('[')) {
      literalUrls ??= new Set(draft.literalUrls)
      literalUrls.add(item.url)
    }
    if (text !== '') text += '\n'
    if (item.hintTransactionId) {
      prefills ??= new Map(draft.prefills)
      if (row < 0) row = text.split('\n').length - 1
      prefills.set(row, { transactionId: item.hintTransactionId, hasOutput: !!item.fileName })
    }
    text += entryToText(item)
    if (row >= 0) row += 1 + Number(!!item.fileName) + Number(!!item.checksum)
  }
  return { text, literalUrls: literalUrls ?? draft.literalUrls, prefills: prefills ?? draft.prefills }
}

export type ProxyChoice = 'follow' | 'direct' | 'system' | 'globalManual' | 'custom'

/** 下拉顺序。 */
export const PROXY_CHOICES: readonly ProxyChoice[] = ['follow', 'direct', 'system', 'globalManual', 'custom']

const PROXY_DIRECT_SENTINEL = 'direct://'
const PROXY_SYSTEM_SENTINEL = 'system://'

/** 生成 `proxyUrl` wire 值；`manualUrl` 为全局手动代理 URL（空 = 未配置）。 */
export function proxyWire(choice: ProxyChoice, manualUrl: string, customUrl: string): string {
  switch (choice) {
    case 'follow':
      return ''
    case 'direct':
      return PROXY_DIRECT_SENTINEL
    case 'system':
      return PROXY_SYSTEM_SENTINEL
    case 'globalManual':
      return manualUrl
    case 'custom':
      return customUrl.trim()
  }
}

/** 从 daemon 配置拼出全局手动代理 URL：`type://[user[:pass]@]host:port`；未配置返回空串。 */
export function manualProxyUrl(config: Readonly<Record<string, string>>): string {
  const value = (key: string) => (config[key] ?? '').trim()
  const host = value('proxy_host')
  const port = Number.parseInt(value('proxy_port'), 10)
  if (host === '' || !Number.isFinite(port) || port <= 0) return ''
  const type = value('proxy_type') || 'http'
  const user = config.proxy_username ?? ''
  const password = config.proxy_password ?? ''
  let url = `${type}://`
  if (user !== '') {
    url += encodeURIComponent(user)
    if (password !== '') url += `:${encodeURIComponent(password)}`
    url += '@'
  }
  return `${url}${host}:${port}`
}

/** 预设 UA（key → UA 字符串）。与桌面端 new_download.rs 保持同步。 */
export const UA_PRESETS: readonly { key: string; value: string }[] = [
  {
    key: 'chrome',
    value: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36',
  },
  { key: 'firefox', value: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:147.0) Gecko/20100101 Firefox/147.0' },
  {
    key: 'edge',
    value:
      'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36 Edg/145.0.3800.70',
  },
  {
    key: 'safari',
    value: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.3.1 Safari/605.1.15',
  },
]

export const UA_PRESET_DEFAULT = 'default'
export const UA_PRESET_CUSTOM = 'custom'

/** UA 预设下拉顺序：继承全局 → 各浏览器 → 自定义。 */
export const UA_PRESET_KEYS: readonly string[] = [UA_PRESET_DEFAULT, ...UA_PRESETS.map((p) => p.key), UA_PRESET_CUSTOM]

/** UA 字符串 → 预设键；空 = default，未命中 = custom。 */
export function detectUaPreset(ua: string): string {
  if (ua === '') return UA_PRESET_DEFAULT
  return UA_PRESETS.find((p) => p.value === ua)?.key ?? UA_PRESET_CUSTOM
}

/** 预设键 → UA 字符串（default → 空）。 */
export function uaPresetValue(key: string): string {
  return UA_PRESETS.find((p) => p.key === key)?.value ?? ''
}

/** 线程数下拉预设（「自动」与「自定义」之间的固定档位）。 */
export const THREAD_PRESETS: readonly number[] = [1, 4, 8, 16, 32, 64]
/** 自定义线程数上限（= 引擎单任务连接上限）。 */
export const MAX_THREADS = MAX_TASK_SEGMENTS

/** 线程选择：`auto` / 预设档位数字字符串 / `custom`。 */
export type ThreadChoice = 'auto' | 'custom' | `${number}`

/** 由默认分段数推导初始选择：0 = 自动，预设内 = 预设，其余 = 自定义。 */
export function threadChoiceFromSegments(segments: number): ThreadChoice {
  if (segments <= 0) return 'auto'
  if (THREAD_PRESETS.includes(segments)) return `${segments}`
  return 'custom'
}

/** 自定义输入 → segments：非法 / 小于 1 = 0（自动），上限 MAX_THREADS。 */
export function customSegments(text: string): number {
  const value = Number.parseInt(text.trim(), 10)
  return Number.isFinite(value) && value >= 1 ? Math.min(value, MAX_THREADS) : 0
}

/** 哈希校验算法（wire 字面量，无本地化），默认 sha-256。 */
export const HASH_ALGORITHMS: readonly string[] = ['md5', 'sha-1', 'sha-256', 'sha-512']
export const DEFAULT_HASH_ALGORITHM = 'sha-256'

/** `algo=hexhash`；哈希值为空时返回空串（跳过校验）。 */
export function checksumSpec(algorithm: string, hash: string): string {
  const trimmed = hash.trim()
  return trimmed === '' ? '' : `${algorithm}=${trimmed}`
}

/**
 * 新建框「来源页」的自动带入值（对齐 GPUI `captured_referrer`）：仅「单条链接且是带 http(s) 来源页的外部捕获」
 * 时取捕获的来源页；批量时返回空，各捕获由 agent 沿用自己的来源页（表单填了值才整批覆盖）。
 * `about:client` 之类非 http(s) 的占位值、`://` 后为空的值不是真实来源页，不带入。
 */
export function capturedReferrer(entries: readonly UrlEntry[], captures: readonly { url: string; referrer: string }[]): string {
  if (entries.length !== 1) return ''
  const referrer = rustTrim(captures.find((capture) => capture.url === entries[0].url)?.referrer ?? '')
  const sep = referrer.indexOf('://')
  if (sep < 0) return ''
  const scheme = asciiLower(referrer.slice(0, sep))
  return (scheme === 'http' || scheme === 'https') && referrer.length > sep + 3 ? referrer : ''
}

/** 整批共享的表单选项。`rename` / HTTP 认证 / 高级面板校验值只作用于单条提交。 */
export interface DraftOptions {
  saveDir: string
  segments: number
  cookies: string
  referrer: string
  proxyUrl: string
  userAgent: string
  queueId: string
  checksum: string
  ignoreTlsErrors: boolean
  headers: Record<string, string>
  startPaused: boolean
  rename: string
  httpUser: string
  httpPassword: string
  saveSiteAuth: boolean
}

/**
 * 每条条目一个 CreateTaskRequest，共享字段来自 DraftOptions。
 * 单条时重命名优先于 `out=`、高级面板校验值优先于 `checksum=`、附带 HTTP 认证；
 * 多条时仅使用条目自带的文件名 / 校验值。
 */
export function buildRequests(entries: readonly UrlEntry[], options: DraftOptions): CreateTaskRequest[] {
  const single = entries.length === 1
  const hasHeaders = Object.keys(options.headers).length > 0
  return entries.map((item) => ({
    url: item.url,
    fileName: single && options.rename !== '' ? options.rename : item.fileName,
    saveDir: options.saveDir,
    segments: options.segments,
    cookies: options.cookies,
    referrer: options.referrer,
    proxyUrl: options.proxyUrl,
    userAgent: options.userAgent,
    queueId: options.queueId,
    checksum: single && options.checksum !== '' ? options.checksum : item.checksum,
    ignoreTlsErrors: options.ignoreTlsErrors,
    headers: hasHeaders ? options.headers : undefined,
    startPaused: options.startPaused,
    httpUser: single ? options.httpUser : '',
    httpPassword: single ? options.httpPassword : '',
    saveSiteAuth: single && options.saveSiteAuth,
  }))
}

/**
 * `daemon.task.createMany` 的整批共享选项 + 逐条条目（对齐 GPUI `build_requests` 的单条覆盖）。
 * `common` 的 url / fileName / checksum 恒为空，由条目决定；`single` 默认按条目数判定，
 * 外部捕获等拆分提交时由调用方按整个表单的条目数传入。
 */
export function buildBatch(entries: readonly UrlEntry[], options: DraftOptions, single = entries.length === 1): { common: CreateTaskRequest; items: CreateTaskItem[] } {
  const [shared] = buildRequests([{ url: '', fileName: '', checksum: '' }], options)
  const common: CreateTaskRequest = {
    ...shared,
    fileName: '',
    checksum: '',
    httpUser: single ? options.httpUser : '',
    httpPassword: single ? options.httpPassword : '',
    saveSiteAuth: single && options.saveSiteAuth,
  }
  const items = entries.map((entry) => ({
    ...dispatchInput(entry, single ? options.rename : ''),
    checksum: single && options.checksum !== '' ? options.checksum : entry.checksum,
  }))
  return { common, items }
}

/** A rename is explicit even when it restores the exact browser suggestion. */
export function dispatchInput(entry: UrlEntry, rename: string) {
  const fileName = rename || entry.fileName
  return rename || !entry.hintTransactionId || !fileName
    ? { url: entry.url, fileName }
    : { url: entry.url, fileName, nameIsHint: true }
}

function explicitCaptureName(entry: UrlEntry, fileName: string, rename: string): boolean {
  return !!rustTrim(fileName) && (!!rename || !entry.hintTransactionId)
}

export function captureResolveParams(
  transactionId: string, entry: UrlEntry, request: CreateTaskRequest, rename: string, disableCategoryRoute: boolean,
): CaptureResolveParams {
  const fileNameExplicit = explicitCaptureName(entry, request.fileName ?? '', rename)
  return {
    transactionId, accepted: true, disableCategoryRoute, fileNameExplicit,
    // The agent supplies the original name for this transaction, never a stale prefill.
    request: fileNameExplicit || !request.fileName ? request : { ...request, fileName: '' },
  }
}

/** 是否单条 http(s) 链接（清单预解析 / 站点凭据回填的前置条件）。 */
export function isHttpUrl(url: string): boolean {
  const lower = asciiLower(url)
  return lower.startsWith('http://') || lower.startsWith('https://')
}

export function isMagnetUrl(url: string): boolean {
  return asciiLower(url.slice(0, 7)) === 'magnet:'
}
