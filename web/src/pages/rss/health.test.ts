import { expect, test } from 'bun:test'
import { CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS, RSS_ITEM_STATUS, TASK_STATUS } from '../../lib/rpc/protocol'
import type { RpcState, RssItemDto } from '../../lib/rpc'
import { awaitingRefresh, canDisableSource, failedTaskCreatedAt, matchesDiagnosis, type DiagnosisTarget } from './health'

test('a failed subscription can be disabled only on the current connected host and revision', () => {
  const source = { sourceId: 's', updatedAt: 15, enabled: true, lastError: 'remoteAuth' }
  const snapshot = { daemonConnected: true, daemon: { rssSources: [source] } }
  const ready = { connection: { phase: 'ready' }, hello: { instanceId: 'host' }, snapshot }
  const canDisable = (change: object) => canDisableSource({ ...ready, ...change } as unknown as RpcState, 'host', source)
  expect(canDisable({})).toBe(true)
  expect(canDisable({ connection: { phase: 'reconnecting' } })).toBe(false)
  expect(canDisable({ hello: { instanceId: 'replacement' } })).toBe(false)
  expect(canDisable({ snapshot: { ...snapshot, daemonConnected: false } })).toBe(false)
  for (const rssSources of [[], [{ ...source, updatedAt: 16 }], [{ ...source, enabled: false }]]) {
    expect(canDisable({ snapshot: { ...snapshot, daemon: { rssSources } } })).toBe(false)
  }
})

test('acceptance and starting another fetch are not success; both outcome types retire the request receipt', () => {
  const prior = { failCount: 1, lastSuccessAt: 30, lastFetchAt: 60 }
  const started = { ...prior, lastFetchAt: 75 }
  expect(awaitingRefresh(prior, started)).toBe(true)
  expect(awaitingRefresh(prior, { ...started, failCount: 2 })).toBe(false)
  expect(awaitingRefresh(prior, { ...started, failCount: 0, lastSuccessAt: 80 })).toBe(false)
})

const target: DiagnosisTarget = {
  instanceId: 'server', sourceId: 's', revision: 4, guid: 'https://example.test/feed?private=1', taskId: 'task', createdAt: '2026-01-01',
}
const item = { sourceId: target.sourceId, guid: target.guid, taskId: target.taskId, status: RSS_ITEM_STATUS.downloaded } as RssItemDto

test('a failed badge cannot switch to another source, item, task or pre-task failure', () => {
  expect(matchesDiagnosis(target, 's', item)).toBe(true)
  expect(matchesDiagnosis(target, 'other', item)).toBe(false)
  expect(matchesDiagnosis(target, 's')).toBe(false)
  for (const change of [{ sourceId: 'other' }, { guid: 'other' }, { taskId: 'other' }, { taskId: '' },
    { status: RSS_ITEM_STATUS.new, reason: 'torrent_fetch_failed' }, { status: RSS_ITEM_STATUS.ignored, reason: 'task_removed' }]) {
    expect(matchesDiagnosis(target, 's', { ...item, ...change })).toBe(false)
  }
})

test('a stale, incomplete, replaced or recovered task cannot own subscription diagnostics', () => {
  const task = { taskId: target.taskId, createdAt: target.createdAt, status: TASK_STATUS.error }
  const daemon = { tasks: [task], rssItemRevisions: { s: 4 }, rssSources: [{ sourceId: 's' }] }
  const snapshot = { daemonConnected: true, daemon }
  const hello = { instanceId: target.instanceId, capabilities: [CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS] }
  const ready = { connection: { phase: 'ready' }, hello, snapshot }
  const owns = (change: object) => failedTaskCreatedAt({ ...ready, ...change } as unknown as RpcState, target) === target.createdAt
  expect(owns({})).toBe(true)
  expect(owns({ hello: { ...hello, instanceId: 'another' } })).toBe(false)
  expect(owns({ hello: { ...hello, capabilities: [] } })).toBe(false)
  expect(owns({ connection: { phase: 'reconnecting' } })).toBe(false)
  expect(owns({ snapshot: { ...snapshot, daemonConnected: false } })).toBe(false)
  for (const change of [{ tasks: [] }, { taskTotal: 50 }, { rssSources: [] }, { rssItemRevisions: { s: 5 } },
    { tasks: [{ ...task, status: TASK_STATUS.completed }] }, { tasks: [{ ...task, createdAt: '2026-02-02' }] }]) {
    expect(owns({ snapshot: { ...snapshot, daemon: { ...daemon, ...change } } })).toBe(false)
  }
})
