import { expect, jest, spyOn, test } from 'bun:test'
import type { DownloadDiagnosticFinding as Finding } from './rpc'
import { downloadGuidance, limitRate, previewGuidance, sampleDelay } from './downloadGuidance'
import { watchSampleExpiry } from './sampleExpiry'

// Read the shared protocol fixture only in Bun tests.
declare const Bun: { file(path: URL): { json(): Promise<unknown> } }
const scenarios = await Bun.file(new URL('../../../native/protocol/tests/fixtures/download_guidance.json', import.meta.url)).json() as {
  name: string; task: boolean; stale: boolean; findings: Finding[]
  guide: string; action: string; alerts: string[]; limits: string[]
}[]
for (const scenario of scenarios) {
  test(`download guidance: ${scenario.name}`, () => {
    const result = downloadGuidance(scenario.findings, scenario.task, scenario.stale)
    expect(result.guide).toBe(scenario.guide)
    expect(result.action).toBe(scenario.action)
    expect(result.alerts.map((item) => item.code)).toEqual(scenario.alerts)
    expect(result.limits.map((item) => item.code)).toEqual(scenario.limits)
  })
}

test('remote transfer failures show task-specific guidance, not network settings', () => {
  for (const code of ['restartRequired', 'transferCancelled']) {
    const fact: Finding = { code, layer: 'task', level: 'error' }
    const result = downloadGuidance([fact], true, false)
    expect(result.guide).toBe(code)
    expect(result.action).toBe('')
    expect(downloadGuidance([fact], false, false).guide).toBe('unknown')
  }
})

test('preview reuses verified transfer facts without pointing users at task actions', () => {
  for (const value of [401, 403, 404, 407, 429, 418, 500, 599]) {
    const code = [418, 500, 599].includes(value) ? 'httpStatus' : `http${value}`
    const fact: Finding = { code, level: 'error', layer: 'task', value }
    if (value === 407) {
      fact.layer = 'network'
      fact.action = 'settings'
    }
    const guide = value >= 500 ? 'previewHttpServer' : value === 418 ? 'previewHttpStatus' : `previewHttp${value}`
    expect(previewGuidance(fact)).toEqual({ code, value, guide })
  }
  for (const code of ['netDns', 'netTls', 'netTimeout', 'netRefused', 'netConnectTimeout', 'netReset', 'netConnect',
    'netInterrupted', 'netStalled', 'netUnreachable']) {
    expect(previewGuidance({ code, level: 'error', layer: 'network', action: 'settings' }))
      .toEqual({ code, guide: 'previewNetwork' })
  }
  for (const code of ['feedMissing', 'feedInvalid', 'feedUnsupported', 'feedLimit', 'feedUnsafe', 'feedUnknown']) {
    expect(previewGuidance({ code, level: 'error', layer: 'protocol' })).toEqual({ code, guide: code })
  }
})

test('preview never projects arbitrary codes, mismatched status, layers, values or actions', () => {
  const http: Finding = { code: 'http403', value: 403, layer: 'task', level: 'error' }
  const net: Finding = { code: 'netDns', layer: 'network', level: 'error', action: 'settings' }
  const feed: Finding = { code: 'feedUnsafe', layer: 'protocol', level: 'error' }
  const malformed: (Finding | undefined)[] = [
    undefined, { ...http, value: undefined }, { ...http, value: 401 }, { ...http, code: 'httpStatus' },
    { ...http, layer: 'network' }, { ...http, action: 'settings' }, { ...http, code: 'httpStatus', value: 600 },
    { ...http, code: 'httpStatus', value: 400.1 }, { ...http, code: 'http407', value: 407, layer: 'network' },
    { ...net, code: 'netPrivate?secret' }, { ...net, value: 0 }, { ...net, action: undefined }, { ...net, layer: 'task' },
    { ...feed, code: 'feedFuture' }, { ...feed, action: 'retry' }, { ...feed, value: 0 }, { ...feed, level: 'ok' },
    { ...feed, layer: 'task' }, { ...feed, code: 'rangeFailure' }, { ...feed, code: 'constructor' },
  ]
  for (const item of malformed) expect(previewGuidance(item)).toEqual({ code: 'feedUnknown', guide: 'feedUnknown' })
})

const downloading: Finding = { code: 'downloading', layer: 'task', level: 'info' }
const idle: Finding = { code: 'noProgress', layer: 'protocol', level: 'info' }

test('unknown task status cannot be promoted to success by an independent directory check', () => {
  const result = downloadGuidance([
    { code: 'unknownStatus', layer: 'task', level: 'unknown' },
    { code: 'tlsIgnored', layer: 'network', level: 'warning', action: 'settings' },
    { code: 'directoryOk', layer: 'device', level: 'ok' },
  ], true, false)
  expect(result.guide).toBe('unknown')
  expect(result.action).toBe('')
  expect(result.alerts.map((item) => item.code)).toEqual(['tlsIgnored', 'directoryOk'])
})

test('invalid transfer metrics never invent peers, progress or caps', () => {
  for (const value of [-1, 0.25, Number.NaN, Number.POSITIVE_INFINITY, Number.MAX_SAFE_INTEGER + 1]) {
    const projected = downloadGuidance([downloading, { ...idle, code: 'connectedPeers', value },
      { ...idle, layer: 'policy', code: 'btLimit', value }, idle], true, false)
    expect(projected.guide).toBe('noProgress')
    expect(projected.peers).toBeUndefined()
    expect(projected.limits).toEqual([])
  }
})

test('malformed proxy errors cannot route to settings or a secondary queue action', () => {
  for (const value of [403, 407.1, -407]) {
    const projected = downloadGuidance([{ code: 'http407', layer: 'network', level: 'error', action: 'settings', value },
      { ...downloading, code: 'queued', action: 'queue' }], true, false)
    expect(projected.guide).toBe('unknown')
    expect(projected.action).toBe('')
  }
})

test('a BT route is not a peer count; preserve no-progress evidence until the sample ages out', () => {
  const facts: Finding[] = [downloading, { ...idle, code: 'btTrackerProxy', layer: 'network' }, idle]
  const received = 10_000
  const project = (now: number) => downloadGuidance(facts, true, sampleDelay(received, now) === 0)
  const active = project(39_999)
  expect(active.guide).toBe('btUnknown')
  expect(active.main?.code).toBe('noProgress')
  expect(active.peers).toBeUndefined()
  for (const now of [40_000, 4_000_000, 9_999]) {
    expect(project(now).guide).toBe('stale')
    expect(project(now).alerts).toEqual([])
  }
  expect(downloadGuidance([downloading], true, true).guide).toBe('downloading')
})

test('only the current sample expires once after sleep, with no delayed old callback', () => {
  const page = new EventTarget()
  const viewport = new EventTarget()
  const expired: string[] = []
  let now = 1000
  jest.useFakeTimers()
  try {
    spyOn(Date, 'now').mockImplementation(() => now)
    const cancel = watchSampleExpiry(now, () => expired.push('old'), page, viewport)
    now += 1000
    cancel()
    const stop = watchSampleExpiry(now, () => expired.push('current'), page, viewport)
    try {
      now += 29_999
      page.dispatchEvent(new Event('visibilitychange'))
      expect(expired).toEqual([])
      now += 60_000
      viewport.dispatchEvent(new Event('pageshow'))
      expect(expired).toEqual(['current'])
      viewport.dispatchEvent(new Event('focus'))
      jest.advanceTimersByTime(90_000)
      expect(expired).toEqual(['current'])
    } finally {
      stop()
    }
  } finally {
    jest.restoreAllMocks()
    jest.useRealTimers()
  }
})

test('limits use queue KiB/s versus byte rates, without truncating large settings', () => {
  const cap = (code: string, value: number) => limitRate({ level: 'info', layer: 'policy', code, value })
  expect(cap('queueLimit', 1)).toBe('1 KiB/s')
  expect(cap('queueLimit', 1024)).toBe('1 MiB/s')
  expect(cap('globalLimit', 1)).toBe('1 B/s')
  expect(cap('taskLimit', 1536)).toBe('1.5 KiB/s')
  expect(cap('gameLimit', 2 ** 40)).toBe('1048576 MiB/s')
  expect(cap('btLimit', 0)).toBe('')
})
