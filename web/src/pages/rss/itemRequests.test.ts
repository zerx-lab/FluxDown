import { expect, test } from 'bun:test'
import type { RssItemActionParams, RssItemDto } from '../../lib/rpc'
import { actOnItems, loadItems } from './itemRequests'

function row(index: number): RssItemDto {
  return {
    sourceId: 'feed', guid: String(index), title: '', link: '', enclosureUrl: '', enclosureLength: 0,
    pubDate: 0, fetchedAt: 0, status: 0, taskId: '', episodeKey: '', reason: '',
  }
}

const entries = Array.from({ length: 501 }, (_, index) => row(index))

test('a reload after an event retains the last page and updates its task link', async () => {
  let taskId = ''
  const reload = () => loadItems('feed', async ({ sourceId, offset }) => {
    expect(sourceId).toBe('feed')
    if (offset === 0) return entries.slice(0, 500)
    expect(offset).toBe(500)
    return [{ ...row(500), taskId }]
  }, () => false)
  expect(await reload()).toEqual(entries)
  taskId = 'downloaded'
  expect((await reload()).at(-1)).toEqual({ ...row(500), taskId })
})

test('a host ignoring offset cannot cause an infinite load or duplicate the first page', async () => {
  let calls = 0
  const page = entries.slice(0, 500)
  const items = await loadItems('feed', async () => {
    if (++calls > 2) throw new Error('repeated page')
    return page
  }, () => false)
  expect(items).toEqual(page)
  expect(calls).toBe(2)
})

test('an obsolete load stops before requesting another page', async () => {
  let cancelled = false
  await loadItems('feed', async ({ offset }) => {
    expect(offset).toBe(0)
    cancelled = true
    return entries.slice(0, 500)
  }, () => cancelled)
})

test('a 501-item download sends sequential bounded batches and reports actual failures', async () => {
  const guids = entries.map((item) => item.guid)
  const requests: RssItemActionParams[] = []
  const cleared: string[] = []
  const result = await actOnItems('feed', guids, 'download', async (params) => {
    requests.push(params)
    if (!('guids' in params) || !params.guids) throw new Error('expected download batch')
    const n = params.guids.length
    return requests.length === 1 ? { ok: true, done: n - 2, failed: 2 } : { ok: true, done: n, failed: 0 }
  }, (batch, complete) => {
    if (complete) cleared.push(...batch)
  })
  expect(requests).toEqual(Array.from({ length: Math.ceil(guids.length / 16) }, (_, index) => ({
    sourceId: 'feed', action: 'download', guids: guids.slice(index * 16, (index + 1) * 16),
  })))
  expect(result).toEqual({ done: 499, failed: 2 })
  expect(cleared).toEqual(guids.slice(16))
})

test('legacy ACKs, rejected downloads, inconsistent counts and RPC failures never report a queued task', async () => {
  for (const receipt of [{ ok: true }, { ok: true, done: 0, failed: 1 }, { ok: true, done: 1, failed: 1 }, null] as const) {
    const result = await actOnItems('feed', ['id'], 'download', async () => {
      if (!receipt) throw new Error('disconnected')
      return receipt
    }, (_, complete) => expect(complete).toBe(false))
    expect(result).toEqual({ done: 0, failed: 1 })
  }
})
