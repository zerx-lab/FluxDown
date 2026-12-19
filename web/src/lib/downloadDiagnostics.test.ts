import { expect, test } from 'bun:test'
import { diagnosticContext, diagnosticSettings, invalidatesReview, recheckBaseline, recheckOutcome, safeDiagnosticSummary, taskDisplayName } from './downloadDiagnostics'
import type { DownloadDiagnosticFinding, GameModeStatusDto, RpcState, TaskDto } from './rpc'
import { shallowEqual } from './rpc'
import { applyAgentEvents } from './rpc/apply'

function reviewState(gameMode?: GameModeStatusDto): RpcState {
  const task = { taskId: 'a', status: 3, seedingStatus: 1, saveDir: '/task', errorMessage: '' }
  return {
    connection: { phase: 'ready' }, hello: { instanceId: 'server' },
    snapshot: {
      daemonConnected: true, gameMode,
      daemon: { config: { revision: 1 }, runtimeStats: { saveDir: '/default' }, tasks: [task], taskRuntime: {}, pendingSelections: [] },
    },
  } as unknown as RpcState
}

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

test('game samples keep reviews unless the effective download limit changes, including A → B → A', () => {
  const sample = (data: GameModeStatusDto) => ({ type: 'gameModeChanged', data } as const)
  for (const taskId of [undefined, 'a']) {
    for (const active of [false, true]) {
      const mode = { active, effectiveDownloadLimitBytes: 1024 }
      const state = reviewState(mode)
      const before = diagnosticContext(state, taskId)!
      const same = sample({ ...mode, effectiveDownloadLimitBytes: active ? 1024 : 2048, currentCpuPercent: 90, effectiveUploadLimitBytes: 512 })
      state.snapshot = applyAgentEvents(state.snapshot!, [same])
      expect(shallowEqual(before, diagnosticContext(state, taskId))).toBe(true)
      expect(invalidatesReview({ service: 'agent', event: same }, before)).toBe(false)
      const changed = sample({ ...mode, active: !active })
      const batch = [changed, sample(mode)]
      state.snapshot = applyAgentEvents(state.snapshot, batch)
      expect(shallowEqual(before, diagnosticContext(state, taskId))).toBe(true)
      expect(batch.some((event) => invalidatesReview({ service: 'agent', event }, before))).toBe(true)
      const newLimit = sample({ active: true, effectiveDownloadLimitBytes: 2048 })
      expect(invalidatesReview({ service: 'agent', event: newLimit }, before)).toBe(true)
      expect(invalidatesReview({ service: 'agent', event: sample({ active: true }) }, before)).toBe(active)
      state.snapshot = applyAgentEvents(state.snapshot, [newLimit])
      expect(shallowEqual(before, diagnosticContext(state, taskId))).toBe(false)
    }
  }
})

test('seeding samples retain the task directory and only a real move or status change invalidates review', () => {
  const state = reviewState()
  const before = diagnosticContext(state, 'a')!
  const progress = (saveDir: string, status = 3) => ({
    type: 'daemon', data: { type: 'engine', data: {
      type: 'taskProgress', taskId: 'a', status, saveDir, seedingStatus: 1, seedingTimeSecs: 90, uploadedBytes: 10,
      downloadedBytes: 50, totalBytes: 50, speed: 0, uploadSpeed: 1, fileName: '', url: '', errorMessage: '', seedingMessage: '',
    } },
  } as const)
  state.snapshot = applyAgentEvents(state.snapshot!, [progress('')])
  expect(shallowEqual(before, diagnosticContext(state, 'a'))).toBe(true)
  expect(invalidatesReview({ service: 'agent', event: progress('') }, before)).toBe(false)
  expect(invalidatesReview({ service: 'daemon', event: progress('/task').data }, before)).toBe(false)
  expect(invalidatesReview({ service: 'agent', event: progress('', 2) }, before)).toBe(true)
  expect(invalidatesReview({ service: 'agent', event: progress('/other') }, before)).toBe(true)
  expect(invalidatesReview({ service: 'agent', event: progress('/other') }, diagnosticContext(state)!)).toBe(false)
})

test('environment directory rechecks follow the default directory, not a selected task directory', () => {
  const state = reviewState()
  const environment = diagnosticContext(state)!
  const task = diagnosticContext(state, 'a')!
  const event = { type: 'runtimeStatsChanged', data: { ...state.snapshot!.daemon.runtimeStats, saveDir: '/other' } } as const
  expect(invalidatesReview({ service: 'daemon', event }, environment)).toBe(true)
  expect(invalidatesReview({ service: 'daemon', event }, task)).toBe(false)
  state.snapshot = applyAgentEvents(state.snapshot!, [{ type: 'daemon', data: event }])
  expect(diagnosticContext(state)?.destination).toBe('/other')
  expect(shallowEqual(task, diagnosticContext(state, 'a'))).toBe(true)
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
  const state = reviewState()
  const other = diagnosticContext(state, 'b')!
  expect(invalidatesReview(event, diagnosticContext(state, 'a')!)).toBe(true)
  expect(invalidatesReview(event, other)).toBe(false)
  expect(invalidatesReview({ service: 'agent', event: { type: 'sessionChanged', data: null } }, other)).toBe(true)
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
