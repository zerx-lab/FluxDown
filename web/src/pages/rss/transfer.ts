import type { PortableRssSource, RssExportResult, RssTransferParams, RssTransferResult } from '../../lib/rpc'

const MAX_BYTES = 1024 * 1024
const MAX_ROWS = 500
const encoder = new TextEncoder()
const sensitiveText = /(?:token|passkey|password|secret|api[-_]?key|auth(?:orization)?|signature|session|cookie|bearer|access[-_]key|private[-_]key|credential|login|key|sig|pass|pwd)\s*[:=]|bearer\s+|https?:\/\//iu
const sensitivePath = /token|passkey|password|secret|api[-_]?key|auth|signature|session|cookie|bearer|access[-_]key|private[-_]key|credential|login|^(?:key|sig|pass|pwd)$/i

export class TransferTooLarge extends Error {}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function boundedText(value: unknown, limit: number): value is string {
  return typeof value === 'string' && value.length <= limit && !/[\p{Cc}\p{Cs}]/u.test(value) && encoder.encode(value).length <= limit
}

function portableText(value: unknown, limit: number): boolean {
  return boundedText(value, limit) && !sensitiveText.test(value)
    && !(value.includes('://') && /[a-z][a-z0-9+.-]*:\/\/[^/\s?#]*@/iu.test(value))
}

function byteLength(value: string): number {
  return /[^\x00-\x7f]/.test(value) ? encoder.encode(value).length : value.length
}

function opaqueSegment(segment: string): boolean {
  if (byteLength(segment) < 16) return false
  if (/[a-f0-9]{16}/i.test(segment)) return true
  return segment.split(/[.~]/).some((part) => byteLength(part) >= 16
    && Number(/[a-z]/.test(part)) + Number(/[A-Z]/.test(part)) + Number(/[0-9]/.test(part)) >= 2)
}

// Mirror the engine's portable subset. Inspect the raw path before URL normalizes dot segments.
function portableUrl(value: unknown): boolean {
  if (!boundedText(value, 4096) || !/^https?:\/\/[^/]/i.test(value) || /[\s\\@?#%=;&]/.test(value)) return false
  const path = value.indexOf('/', value.indexOf('://') + 3)
  const authority = value.slice(value.indexOf('://') + 3, path < 0 ? undefined : path)
  if (!authority.startsWith('[') && authority.split(':')[0]?.split('.').some((label) =>
    byteLength(label) >= 24 || opaqueSegment(label),
  )) return false
  if (path >= 0 && value.slice(path).split('/').some((segment) =>
    segment.length >= 24 || /[^a-zA-Z0-9._~-]/.test(segment) || opaqueSegment(segment) || sensitivePath.test(segment),
  )) return false
  try {
    return new URL(value).hostname !== ''
  } catch {
    return false
  }
}

function integer(value: unknown, min: number, max = Number.MAX_SAFE_INTEGER): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= min && value <= max
}

function portableSource(row: unknown): row is PortableRssSource {
  // Every required property is a scalar. Reject the entire row on any extra key, including provider data.
  return record(row) && Object.keys(row).length === 14 && portableUrl(row.url)
    && portableText(row.name, 512) && portableText(row.includePattern, 2048) && portableText(row.excludePattern, 2048)
    && integer(row.intervalMinutes, 1, 2_147_483_647) && integer(row.maxPerFetch, 1, 100)
    && integer(row.sizeMinBytes, 0) && integer(row.sizeMaxBytes, 0)
    && (row.sizeMaxBytes === 0 || row.sizeMinBytes <= row.sizeMaxBytes)
    && typeof row.useRegex === 'boolean' && typeof row.smartEpisode === 'boolean'
    && typeof row.autoDownload === 'boolean' && typeof row.startPaused === 'boolean'
    && typeof row.notifyOnDownload === 'boolean' && typeof row.sendReferer === 'boolean'
}

function parse(text: string): unknown[] {
  const envelope: unknown = JSON.parse(text)
  if (!record(envelope) || Object.keys(envelope).length !== 2 || envelope.version !== 1 || !Array.isArray(envelope.sources)) {
    throw new Error('Invalid subscription file')
  }
  if (envelope.sources.length > MAX_ROWS) throw new TransferTooLarge()
  return envelope.sources
}

export type TransferRow = {
  status: RssTransferResult['rows'][number]['status']
  source?: Readonly<PortableRssSource>
}

type Transfer = (params: RssTransferParams) => Promise<RssTransferResult>

// RPC indices are local to the compacted request, never the original file.
async function submit(rows: TransferRow[], action: RssTransferParams['action'], transfer: Transfer): Promise<TransferRow[]> {
  const indices: number[] = []
  const sources: PortableRssSource[] = []
  rows.forEach(({ status, source }, index) => {
    if (status === 'ready' && source) {
      indices.push(index)
      sources.push(source)
    }
  })
  if (!sources.length) return rows
  const reply = await transfer({ action, sources })
  const result = rows.slice()
  const success = action === 'preview' ? 'ready' : 'imported'
  const seen = new Set<number>()
  let count = 0
  for (const { index, status } of reply.rows) {
    if (!integer(index, 0, sources.length - 1) || seen.has(index)
      || (status !== success && status !== 'duplicate' && status !== 'invalid')) throw new Error('Invalid transfer response')
    seen.add(index)
    if (status === success) count++
    result[indices[index]] = status === 'invalid' ? { status } : { status, source: sources[index] }
  }
  if (seen.size !== sources.length || count !== reply.count) throw new Error('Incomplete transfer response')
  return result
}

export async function previewSubscriptions(file: Blob, transfer: Transfer, signal: AbortSignal): Promise<TransferRow[]> {
  if (file.size > MAX_BYTES) throw new TransferTooLarge()
  const bytes = await file.arrayBuffer()
  signal.throwIfAborted()
  const text = new TextDecoder('utf-8', { fatal: true }).decode(bytes)
  const rows = parse(text).map((source): TransferRow => portableSource(source)
    ? { status: 'ready', source: Object.freeze(source) }
    : { status: 'invalid' })
  return submit(rows, 'preview', transfer)
}

export function importSubscriptions(preview: TransferRow[], transfer: Transfer): Promise<TransferRow[]> {
  // Only immutable, preview-approved records are submitted. The daemon parses and deduplicates them again.
  return submit(preview, 'import', transfer)
}

export function exportSubscriptions({ file, count, omitted, tooLarge }: RssExportResult): Blob {
  if (tooLarge || encoder.encode(file).length > MAX_BYTES) throw new TransferTooLarge()
  const sources = parse(file)
  if (sources.length !== count || !integer(omitted, 0) || !sources.every(portableSource)) throw new Error('Invalid subscription export')
  return new Blob([JSON.stringify({ version: 1, sources })], { type: 'application/json;charset=utf-8' })
}
