import { expect, test } from 'bun:test'
import { diagnosticContext, diagnosticSettings, invalidatesReview, recheckBaseline, recheckOutcome, safeDiagnosticSummary, taskDisplayName } from './downloadDiagnostics'
import type { DownloadDiagnosticFinding, RpcState, TaskDto } from './rpc'
import { shallowEqual } from './rpc'

const queued: DownloadDiagnosticFinding = { code: 'queued', level: 'warning', layer: 'task' }
const known = (key: string) => ['downloadDiag_queued', 'downloadDiag_http403'].includes(key) ? 'localized' : key

test('sharing never serializes free text, targets, ids, numbers or prospective codes', () => {
  const summary = safeDiagnosticSummary(known, {
    summary: 'https://user:secret@example.test', reportId: 'private-id', taskId: 'task-id', checks: ['direct'],
    findings: [queued, { ...queued, code: 'http403', value: 123456789 }, { ...queued, code: 'queued\nsecret' }, { ...queued, code: 'futureCode' }],
  })
  expect(summary).toBe('queued\nhttp403')
})

test('a recheck needs positive evidence, not a missing finding or successful retry command', () => {
  const progress: DownloadDiagnosticFinding = { ...queued, code: 'downloading', level: 'info' }
  expect(recheckOutcome(queued, [])).toBe('webDiagUnverified')
  expect(recheckOutcome(queued, [queued])).toBe('webDiagPersists')
  expect(recheckOutcome(queued, [{ ...progress, level: 'unknown' }])).toBe('webDiagUnverified')
  expect(recheckOutcome(queued, [progress])).toBe('webDiagResolved')
  expect(recheckOutcome({ ...queued, code: 'failed' }, [progress])).toBe('webDiagUnverified')
  expect(recheckOutcome({ ...queued, code: 'directoryFailed' }, [progress])).toBe('webDiagUnverified')
})

test('only an explicit successful write verifies directory recovery after passive snapshots', () => {
  const failure: DownloadDiagnosticFinding = { code: 'directoryFailed', layer: 'device', level: 'error' }
  const passive: DownloadDiagnosticFinding[] = [queued, { ...failure, code: 'hostConnected', level: 'ok' }]
  expect(recheckOutcome(failure, passive)).toBe('webDiagUnverified')
  expect(recheckBaseline(known, failure, passive)).toBe(failure)
  expect(recheckOutcome(failure, [{ ...failure, code: 'directoryOk', level: 'info' }])).toBe('webDiagUnverified')
  expect(recheckOutcome(failure, [failure])).toBe('webDiagPersists')
  const verified = [{ ...failure, code: 'directoryOk', level: 'ok' as const }, queued]
  expect(recheckOutcome(failure, verified)).toBe('webDiagResolved')
  expect(recheckBaseline(known, failure, verified)).toBe(queued)
})

test('game policy changes invalidate both environment and task checks', () => {
  const event = { service: 'agent', event: { type: 'gameModeChanged', data: { active: true, effectiveDownloadLimitBytes: 1024 } } } as const
  expect(invalidatesReview(event)).toBe(true)
  expect(invalidatesReview(event, 'task')).toBe(true)
})

test('proxy authentication and network settings are routed by reason, not evidence layer', () => {
  for (const code of ['http407', 'proxyManual', 'routeRuleProxy', 'netDns']) expect(diagnosticSettings(code)).toBe('proxy')
  for (const code of ['nearTaskLimit', 'globalLimit', 'tlsIgnored', 'http403']) expect(diagnosticSettings(code)).toBe('download')
})

test('the task picker preserves long names and spaces but never falls back to source links', () => {
  for (const name of ['D:\\下载  2024\\目录\\a.tar.gz', 'سجل  001', 'é'.repeat(512) + '.7z.001']) {
    expect(taskDisplayName({ fileName: name }, 'unnamed')).toBe(name)
  }
  for (const name of ['', 'https://u:p@host/file?token=secret', 'magnet:?xt=abc', 'ed2k://|file|secret', 'blob:abcd', 'a?access=secret']) {
    expect(taskDisplayName({ fileName: name }, 'unnamed')).toBe('unnamed')
  }
})

test('a route event invalidates even a same-label route and is scoped to one task', () => {
  const route = { type: 'taskRouteChanged', taskId: 'a', route: 'direct' } as const
  const event = { service: 'agent', event: { type: 'daemon', data: { type: 'engine', data: route } } } as const
  expect(invalidatesReview(event, 'a')).toBe(true)
  expect(invalidatesReview(event, 'b')).toBe(false)
  expect(invalidatesReview({ service: 'agent', event: { type: 'sessionChanged', data: null } }, 'b')).toBe(true)
})

test('speed changes keep a report, while dequeue, route, selection, generation and policy changes invalidate it', () => {
  const task = { taskId: 'one', status: 0, autoRoute: 'direct', createdAt: '100', downloadedBytes: 10 } as TaskDto
  const state = {
    connection: { phase: 'ready' }, hello: { instanceId: 'server' },
    snapshot: { daemonConnected: true, daemon: { config: { revision: 1 }, tasks: [task], taskRuntime: {}, pendingSelections: [], queues: [], queuePositions: [] } },
  } as unknown as RpcState
  const before = diagnosticContext(state, task.taskId)
  const daemon = state.snapshot!.daemon
  daemon.tasks = [{ ...task, downloadedBytes: 20 }]
  expect(shallowEqual(before, diagnosticContext(state, task.taskId))).toBe(true)
  for (const patch of [{ status: 1 }, { autoRoute: 'proxy' }, { createdAt: '101' }]) {
    daemon.tasks = [{ ...task, ...patch }]
    expect(shallowEqual(before, diagnosticContext(state, task.taskId))).toBe(false)
  }
  daemon.tasks = [task]
  daemon.pendingSelections = [{ requestId: 'q1', taskId: 'one', deadlineUnixMs: 1234, defaultChoice: { kind: 'cancelled' }, kind: { type: 'bt', files: [] } }]
  expect(shallowEqual(before, diagnosticContext(state, task.taskId))).toBe(false)
  daemon.pendingSelections = []
  daemon.config.revision++
  expect(shallowEqual(before, diagnosticContext(state, task.taskId))).toBe(false)
  state.connection.phase = 'reconnecting'
  expect(diagnosticContext(state, task.taskId)).toBeNull()
})
