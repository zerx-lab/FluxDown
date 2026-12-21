import type { DownloadDiagnosticFinding as Finding } from './rpc'

// Match the agent's facts, not translated text or arbitrary action hints from a host.
const schemas = new Map<string, { layer: Finding['layer']; level: Finding['level']; metric: boolean }>()
function register(layer: Finding['layer'], level: Finding['level'], codes: string, metric = false) {
  for (const code of codes.split(' ')) schemas.set(code, { layer, level, metric })
}
register('device', 'error', 'hostOffline directoryFailed directoryCleanup ioFailure')
register('device', 'ok', 'hostConnected directoryOk')
register('device', 'warning', 'fileMissing writeStalled')
register('device', 'unknown', 'diskUnknown')
register('device', 'info', 'diskFree', true)
register('task', 'unknown', 'tasksLoading unknownStatus')
register('task', 'error', 'taskMissing http401 http403 http404 http429 httpStatus checksumMismatch versionChanged restartRequired transferCancelled failed')
register('task', 'warning', 'selectionPending')
register('task', 'info', 'queued paused downloading preparing')
register('task', 'ok', 'seeding seedQueued completed')
register('network', 'error', 'http407 netDns netTls netConnect netRefused netConnectTimeout netUnreachable netReset netTimeout netInterrupted netStalled')
register('network', 'warning', 'tlsIgnored')
register('network', 'info', 'proxyNone proxySystem proxyManual proxyAuto routeRuleDirect routeRuleProxy routeDirect routeProxy btTrackerProxy')
register('network', 'unknown', 'routeUnknown proxyUnknown')
register('policy', 'warning', 'queueStopped')
register('policy', 'info', 'scheduled queueSchedule nearTaskLimit queueLimiterRetained queueLimiterGlobal')
register('policy', 'info', 'queuePosition queueConcurrency queueLimit taskLimit btLimit gameLimit globalLimit globalConcurrency activeTasks pendingTasks retriesPending stoppedQueues limitedQueues scheduledQueues', true)
register('protocol', 'unknown', 'runtimeMissing runtimeStale speedUnknown')
register('protocol', 'error', 'rangeFailure')
register('protocol', 'info', 'noProgress')
register('protocol', 'info', 'receivedRate writtenRate activeTransfers parallelism connectedPeers segments hlsRemaining', true)

const environment = ['hostOffline', 'hostConnected', 'directoryFailed', 'directoryCleanup', 'directoryOk',
  'gameLimit', 'globalLimit', 'globalConcurrency', 'activeTasks', 'pendingTasks', 'retriesPending', 'stoppedQueues',
  'limitedQueues', 'scheduledQueues', 'diskFree', 'diskUnknown', 'proxyNone', 'proxySystem', 'proxyManual', 'proxyAuto', 'proxyUnknown']
const samples = ['receivedRate', 'writtenRate', 'activeTransfers', 'parallelism', 'connectedPeers', 'segments',
  'hlsRemaining', 'writeStalled', 'noProgress', 'nearTaskLimit']
const caps = ['btLimit', 'taskLimit', 'queueLimit', 'globalLimit', 'gameLimit']

export function validFinding(item: Finding, task = true) {
  const { code, layer, level, value } = item
  const spec = schemas.get(code)
  if (!spec || spec.layer !== layer || spec.level !== level || (!task && !environment.includes(code))) return false
  if (value !== undefined && (!Number.isSafeInteger(value) || value < 0)) return false
  if (code === 'httpStatus') return value !== undefined && value >= 400 && value < 600
  if (code.startsWith('http')) return value === undefined || value === Number(code.slice(4))
  if (code === 'queuePosition') return value !== undefined && value > 0
  return !spec.metric || value !== undefined
}

const feedErrors = ['feedMissing', 'feedInvalid', 'feedUnsupported', 'feedLimit', 'feedUnsafe', 'feedUnknown']
const previewStatuses = new Set([401, 403, 404, 407, 429])

const healthNetwork: Record<string, string> = {
  dns: 'netDns', refused: 'netRefused', 'connect-timeout': 'netConnectTimeout',
  unreachable: 'netUnreachable', reset: 'netReset', tls: 'netTls', timeout: 'netTimeout',
  interrupted: 'netInterrupted', stalled: 'netStalled', connect: 'netConnect',
}

/** Only engine-owned evidence, never status numbers or tags extracted from error messages. */
export function subscriptionFinding(evidence: string): Finding | undefined {
  if (/^rss-health:http:[45][0-9]{2}$/.test(evidence)) {
    const value = Number(evidence.slice(-3))
    if (value === 407) return { code: 'http407', layer: 'network', level: 'error', action: 'settings', value }
    return { code: previewStatuses.has(value) ? `http${value}` : 'httpStatus', layer: 'task', level: 'error', value }
  }
  const prefix = 'rss-health:network:'
  if (evidence.startsWith(prefix)) {
    const tag = evidence.slice(prefix.length)
    const code = Object.hasOwn(healthNetwork, tag) ? healthNetwork[tag] : undefined
    return code ? { code, layer: 'network', level: 'error', action: 'settings' } : undefined
  }
  switch (evidence) {
    case 'rss-health:invalid': return { code: 'feedInvalid', layer: 'protocol', level: 'error' }
    case 'rss-health:limit': return { code: 'feedLimit', layer: 'protocol', level: 'error' }
    case 'rss-health:unsafe': return { code: 'feedUnsafe', layer: 'protocol', level: 'error' }
    case 'rss-health:unknown': return { code: 'feedUnknown', layer: 'protocol', level: 'error' }
    default: return undefined
  }
}

export interface PreviewGuidance {
  code: string
  guide: string
  value?: number
}

/** A preview has no task or host probe. Accept only exact transport facts or feed errors. */
export function previewGuidance(item?: Finding): PreviewGuidance {
  const unknown = { code: 'feedUnknown', guide: 'feedUnknown' }
  if (!item || item.level !== 'error') return unknown
  const { code, layer, value, action } = item
  if (feedErrors.includes(code)) {
    return layer === 'protocol' && action === undefined && value === undefined ? { code, guide: code } : unknown
  }
  if (!validFinding(item) || action !== (layer === 'network' ? 'settings' : undefined)) return unknown
  if (code.startsWith('net') && value === undefined) return { code, guide: 'previewNetwork' }
  if (value === undefined || !code.startsWith('http')) return unknown
  if (previewStatuses.has(value)) {
    return code === `http${value}` ? { code, guide: `previewHttp${value}`, value } : unknown
  }
  return code === 'httpStatus' ? { code, guide: value >= 500 ? 'previewHttpServer' : 'previewHttpStatus', value } : unknown
}

export function sampleDelay(received: number, now: number) {
  return now < received ? 0 : Math.max(0, received + 30_000 - now)
}

/** Timers can be suspended while the tab or device sleeps. Re-read wall time on return. */
export function watchSampleExpiry(received: number, expire: () => void, page: EventTarget = document, viewport: EventTarget = window) {
  let timer: ReturnType<typeof setTimeout>
  const stop = () => {
    clearTimeout(timer)
    page.removeEventListener('visibilitychange', check)
    viewport.removeEventListener('pageshow', check)
    viewport.removeEventListener('focus', check)
  }
  const check = () => {
    clearTimeout(timer)
    const delay = sampleDelay(received, Date.now())
    if (delay) timer = setTimeout(check, delay)
    else {
      stop()
      expire()
    }
  }
  page.addEventListener('visibilitychange', check)
  viewport.addEventListener('pageshow', check)
  viewport.addEventListener('focus', check)
  check()
  return stop
}

export function limitRate(item: Finding) {
  const value = item.value
  if (value === undefined || value <= 0 || !validFinding(item) || !caps.includes(item.code)) return ''
  if (item.code !== 'queueLimit' && value < 1024) return `${value} B/s`
  const kib = item.code === 'queueLimit' ? value : value / 1024
  const number = kib < 1024 ? kib : kib / 1024
  return `${Number(number.toFixed(2))} ${kib < 1024 ? 'KiB/s' : 'MiB/s'}`
}

export type GuidanceAction = 'settings' | 'selection' | 'queue' | ''

function actionFor(item?: Finding): GuidanceAction {
  if (item?.code === 'http407' && item.action === 'settings') return 'settings'
  if (item?.code === 'selectionPending' && item.action === 'selection') return 'selection'
  if (item?.action === 'queue' && ['queueStopped', 'queued', 'queuePosition'].includes(item.code)) return 'queue'
  return ''
}

export function findingGuide(item: Finding) {
  if (item.code === 'httpStatus' && item.value! >= 500) return 'httpServer'
  if (item.code.startsWith('net') && item.code !== 'netDns' && item.code !== 'netTls') return 'netConnect'
  if (item.code === 'queuePosition') return 'queued'
  return item.code
}

export function downloadGuidance(findings: readonly Finding[], task: boolean, expired: boolean) {
  const valid = findings.filter((item) => validFinding(item, task))
  const get = (code: string) => valid.find((item) => item.code === code)
  const sampled = !!get('downloading') && valid.some((item) => samples.includes(item.code))
  const stale = !!get('runtimeStale') || (expired && sampled)
  const result = (guide: string, main?: Finding, transfer = false, peers?: Finding) => ({
    guide, main, sampled, peers, action: actionFor(main),
    alerts: valid.filter((item) => item !== main && !(stale && samples.includes(item.code)) &&
      (item.level === 'error' || item.level === 'warning' || item.code === 'directoryOk' || item.code === 'noProgress')),
    limits: transfer ? caps.map(get).filter((item): item is Finding => !!item && item.value! > 0) : [],
  })
  if (!valid.length || valid[0] !== findings[0] || valid[0].code === 'unknownStatus'
    || (!task && findings.some((item) => !environment.includes(item.code)))) return result('unknown')
  const blocker = get('directoryCleanup') ?? get('hostOffline') ?? get('taskMissing') ?? get('tasksLoading')
    ?? get('directoryFailed') ?? get('selectionPending') ?? valid.find((item) => item.level === 'error') ?? get('fileMissing')
    ?? get('queueStopped') ?? get('paused') ?? get('scheduled') ?? get('queuePosition') ?? get('queued')
    ?? get('seeding') ?? get('seedQueued') ?? get('completed') ?? get('preparing')
  if (blocker) return result(findingGuide(blocker), blocker)
  const downloading = get('downloading')
  if (downloading) {
    if (stale) return result('stale', get('runtimeStale'))
    const stalled = get('writeStalled')
    if (stalled) return result('writeStalled', stalled, true)
    const peers = get('connectedPeers')
    const btLimit = get('btLimit')
    const bt = get('btTrackerProxy') ?? (btLimit?.value ? btLimit : undefined)
    const idle = get('noProgress')
    if (idle) return result(peers ? (peers.value === 0 ? 'peerZero' : 'peerIdle') : bt ? 'btUnknown' : 'noProgress', idle, true, peers)
    const near = get('nearTaskLimit')
    if (near) return result('nearTaskLimit', near, true)
    if (peers) {
      const moving = get('receivedRate')?.value || get('writtenRate')?.value
      return result(moving ? 'peerMoving' : peers.value === 0 ? 'peerZero' : 'peerSeen', peers, true, peers)
    }
    if (bt) return result('btUnknown', bt, true)
    const missing = get('runtimeMissing') ?? get('speedUnknown')
    return missing ? result('sampling', missing, true) : result('downloading', downloading, true)
  }
  const ok = get('directoryOk')
  if (ok) return result('directoryOk', ok)
  if (!task && get('hostConnected')) return result('environment', get('hostConnected'))
  return result('unknown')
}
