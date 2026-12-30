import { expect, test } from 'bun:test'
import type { PortableRssSource, RssTransferParams, RssTransferResult } from '../../lib/rpc'
import { exportSubscriptions, importSubscriptions, previewSubscriptions, TransferTooLarge } from './transfer'

const feed: PortableRssSource = {
  url: 'https://例子.example/rss.xml', name: '动画  シリーズ', intervalMinutes: 30,
  includePattern: 'HD|4K', excludePattern: '', useRegex: false, smartEpisode: true,
  sizeMinBytes: 0, sizeMaxBytes: 4_294_967_296, maxPerFetch: 20, autoDownload: true,
  startPaused: true, notifyOnDownload: true, sendReferer: false,
}

function file(sources: unknown[]): Blob {
  return new Blob([JSON.stringify({ version: 1, sources })])
}

function unexpectedRequest(): never {
  throw new Error('Unexpected transfer RPC')
}

const signal = new AbortController().signal

test('a portable export round-trips UTF-8 and rules, and cannot smuggle host-only fields into a download', async () => {
  const blob = exportSubscriptions({ file: await file([feed]).text(), count: 1, omitted: 2 })
  const preview = await previewSubscriptions(blob, async (params) => {
    expect(params).toEqual({ action: 'preview', sources: [feed] })
    return { count: 1, rows: [{ index: 0, status: 'ready' }] }
  }, signal)
  expect(preview).toEqual([{ status: 'ready', source: feed }])
  const unsafe = await file([{ ...feed, cookies: 'private' }]).text()
  expect(() => exportSubscriptions({ file: unsafe, count: 1, omitted: 0 })).toThrow()
})

test('an over-limit server export shows the size error rather than parsing or saving the empty payload', () => {
  expect(() => exportSubscriptions({ tooLarge: true, file: '', count: 0, omitted: 501 })).toThrow(TransferTooLarge)
})

test('no rejected credential, provider, malformed field or unsafe path reaches preview or its display rows', async () => {
  const forbidden = [
    'sftp://example.org/rss', 'folder://grant', 'https://name:private@example.org/rss',
    'https://example.org/rss?key=private', 'https://example.org/#private', 'https://example.org/feed%253Fkey',
    'https://example.org/%74oken', 'https://example.org/Token/../rss', 'https://example.org/api-key/private',
    'https://example.org/0123456789abcdef01234567', 'https://example.org/key/private', 'https://example.org/rss;private',
    'https://example.org/0123456789aBcDeF', 'https://example.org/ABCDEF0123456789.xml',
    'https://example.org/0123456789abcdef0.rss/../feed',
    'https://0123456789abcdef0123456789abcdef.feeds.example.org/rss',
    'https://甲乙丙丁戊己庚辛.example.org/rss',
    'https://example.org/gHiJkLmNoPqRsTuV.xml', 'https://example.org/ghijklmnopqr_9-v',
    'https://example.org/rss~ZXY9876543210ABC',
  ].map((url) => ({ ...feed, url }))
  const rejected = [
    ...forbidden, null, [], { ...feed, providerId: 'rss' }, { ...feed, providerConfig: '{}' },
    { ...feed, cookies: 'private' }, { ...feed, proxyUrl: 'private' }, { ...feed, credentialRef: 'private' },
    { ...feed, saveDir: '/private' }, { ...feed, queueId: 'private' }, { ...feed, name: 'Authorization: private' },
    { ...feed, includePattern: 'bearer private' }, { ...feed, excludePattern: 'https://example.org/private' },
    { ...feed, name: 'News: ftp://alice:private@example.org/feed' },
    { ...feed, includePattern: 'SFTP://alice@example.org/folder' },
    { ...feed, excludePattern: 'custom+feed://alice:%70rivate@example.org/rss' },
    { ...feed, name: '用'.repeat(171) }, { ...feed, name: 'a\nb' }, { ...feed, useRegex: null },
    { ...feed, intervalMinutes: 0 }, { ...feed, maxPerFetch: 101 }, { ...feed, sizeMinBytes: feed.sizeMaxBytes + 1 },
    { ...feed, sizeMaxBytes: Number.MAX_SAFE_INTEGER + 1 }, { ...feed, startPaused: undefined },
  ]
  const rows = await previewSubscriptions(file(rejected), unexpectedRequest, signal)
  expect(rows).toEqual(rejected.map(() => ({ status: 'invalid' })))
  expect(await importSubscriptions(rows, unexpectedRequest)).toEqual(rows)
})

test('confirmation submits only originally ready rows in file order; concurrent duplicates retain original indices', async () => {
  const existing = { ...feed, includePattern: 'old' }
  const other = { ...feed, includePattern: 'new' }
  // Regex syntax is validated by the daemon, not by the browser's different RegExp dialect.
  const serverRejected = { ...feed, useRegex: true, includePattern: '[' }
  const calls: RssTransferParams[] = []
  async function transfer(params: RssTransferParams): Promise<RssTransferResult> {
    calls.push(params)
    return params.action === 'preview'
      ? { count: 2, rows: [{ index: 2, status: 'invalid' }, { index: 0, status: 'duplicate' }, { index: 1, status: 'ready' }, { index: 3, status: 'ready' }] }
      : { count: 1, rows: [{ index: 0, status: 'duplicate' }, { index: 1, status: 'imported' }] }
  }
  const preview = await previewSubscriptions(file([null, existing, feed, serverRejected, { ...feed, providerId: 'folder' }, other]), transfer, signal)
  expect(calls).toEqual([{ action: 'preview', sources: [existing, feed, serverRejected, other] }])
  expect(preview[3]).toEqual({ status: 'invalid' })
  const result = await importSubscriptions(preview, transfer)
  expect(calls[1]).toEqual({ action: 'import', sources: [feed, other] })
  expect(result.map((row) => row.status)).toEqual(['invalid', 'duplicate', 'duplicate', 'invalid', 'invalid', 'imported'])
  expect(preview[2].status).toBe('ready')
})

test('oversized, malformed or cancelled files never start RPC; empty and maximum batches preserve row counts', async () => {
  let requests = 0
  async function preview({ sources }: RssTransferParams): Promise<RssTransferResult> {
    requests++
    return { count: 0, rows: sources.map((_, index) => ({ index, status: 'duplicate' })) }
  }
  const invalid = [
    new Blob(['{']), new Blob([Uint8Array.of(0xff)]), new Blob(['{"version":2,"sources":[]}']),
    new Blob(['{"version":1,"sources":[],"extra":true}']), new Blob(['{"version":1,"sources":{}}']),
  ]
  for (const blob of invalid) {
    const [result] = await Promise.allSettled([previewSubscriptions(blob, preview, signal)])
    expect(result.status).toBe('rejected')
  }
  for (const blob of [file(Array(501).fill(feed)), new Blob([' '.repeat(1024 * 1024 + 1)])]) {
    const [result] = await Promise.allSettled([previewSubscriptions(blob, preview, signal)])
    expect(result.status === 'rejected' && result.reason instanceof TransferTooLarge).toBe(true)
  }
  const controller = new AbortController()
  const pending = previewSubscriptions(file([feed]), preview, controller.signal)
  controller.abort()
  const [cancelled] = await Promise.allSettled([pending])
  expect(cancelled.status).toBe('rejected')
  expect(await previewSubscriptions(file([]), preview, signal)).toEqual([])
  expect(requests).toBe(0)
  const rows = await previewSubscriptions(file(Array(500).fill(feed)), preview, signal)
  expect(rows).toHaveLength(500)
  expect(rows[499].status).toBe('duplicate')
  expect(requests).toBe(1)
})

test('ambiguous or incomplete previews fail closed instead of authorizing a selection', async () => {
  for (const indices of [[0], [0, 0], [0, 2]]) {
    const [result] = await Promise.allSettled([previewSubscriptions(file([feed, feed]), async () => ({
      count: indices.length, rows: indices.map((index) => ({ index, status: 'ready' })),
    }), signal)])
    expect(result.status).toBe('rejected')
  }
})
