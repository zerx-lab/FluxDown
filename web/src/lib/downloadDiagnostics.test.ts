import { expect, test } from 'bun:test'
import { diagnosticContext, editorStillOwned, openDiagnosticEditor, recheckBaseline, recheckMessage, recheckOutcome, reviewInvalidator, reviewProjection, safeDiagnosticSummary, taskDisplayName } from './downloadDiagnostics'
import type { DownloadDiagnosticFinding, GameModeStatusDto, QueueDto, QueuePositionDto, RpcState, TaskDto } from './rpc'
import { shallowEqual } from './rpc'
import { applyAgentEvents } from './rpc/apply'

function reviewState(gameMode?: GameModeStatusDto): RpcState {
  const task = { taskId: 'a', status: 3, seedingStatus: 1, saveDir: '/task', errorMessage: '' }
  return {
    connection: { phase: 'ready' }, hello: { instanceId: 'server' },
    snapshot: {
      daemonConnected: true, gameMode,
      daemon: { config: { revision: 1 }, runtimeStats: { saveDir: '/default' }, tasks: [task], taskRuntime: {}, pendingSelections: [], queues: [], queuePositions: [] },
    },
  } as unknown as RpcState
}

const queued: DownloadDiagnosticFinding = { code: 'queued', level: 'info', layer: 'task' }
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
  expect(recheckOutcome({ ...queued, code: 'failed', level: 'error' }, [progress])).toBe('webDiagUnverified')
  expect(recheckOutcome({ code: 'directoryFailed', level: 'error', layer: 'device' }, [progress])).toBe('webDiagUnverified')
})

test('HTTP rechecks distinguish specific failures, advance the baseline and never echo a stale status', () => {
  const http = (value?: number): DownloadDiagnosticFinding => ({ ...queued, code: 'httpStatus', level: 'error', value })
  const translate = (key: string, params?: Record<string, string | number>) => key === 'downloadDiag_httpStatus' ? `HTTP ${params?.value}` : key
  const previous = http(503)
  const next = http(502)
  expect(recheckOutcome(previous, [previous])).toBe('webDiagPersists')
  const outcome = recheckOutcome(previous, [next])
  expect(outcome).toBe('webDiagUnverified')
  expect(recheckMessage(translate, outcome, previous)).toBe('webDiagUnverified')
  const baseline = recheckBaseline(translate, previous, [next])!
  expect(baseline).toBe(next)
  const repeated = recheckOutcome(baseline, [http(502)])
  expect(repeated).toBe('webDiagPersists')
  expect(recheckMessage(translate, repeated, baseline)).toBe('webDiagPersists · HTTP 502')
  for (const invalid of [undefined, 0, 399, 502.5, 600]) {
    expect(recheckOutcome(previous, [http(invalid)])).toBe('webDiagUnverified')
    expect(recheckOutcome(http(invalid), [http(invalid)])).toBe('webDiagUnverified')
  }
})

test('a recheck after moving from fourth to second never labels the old rank as current', () => {
  const rank: DownloadDiagnosticFinding = { ...queued, code: 'queuePosition', layer: 'policy', value: 4 }
  const translate = (key: string, params?: Record<string, string | number>) => key === 'downloadDiag_queuePosition' ? `Position: ${params?.value}` : key
  const outcome = recheckOutcome(rank, [{ ...rank, value: 2 }])
  expect(outcome).toBe('webDiagPersists')
  expect(recheckMessage(translate, outcome, rank)).toBe('webDiagPersists')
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
      const invalidates = reviewInvalidator(before, [])
      const same = sample({ ...mode, effectiveDownloadLimitBytes: active ? 1024 : 2048, currentCpuPercent: 90, effectiveUploadLimitBytes: 512 })
      state.snapshot = applyAgentEvents(state.snapshot!, [same])
      expect(shallowEqual(before, diagnosticContext(state, taskId))).toBe(true)
      expect(invalidates({ service: 'agent', event: same })).toBe(false)
      const changed = sample({ ...mode, active: !active })
      const batch = [changed, sample(mode)]
      state.snapshot = applyAgentEvents(state.snapshot, batch)
      expect(shallowEqual(before, diagnosticContext(state, taskId))).toBe(true)
      expect(batch.some((event) => invalidates({ service: 'agent', event }))).toBe(true)
      const newLimit = sample({ active: true, effectiveDownloadLimitBytes: 2048 })
      expect(invalidates({ service: 'agent', event: newLimit })).toBe(true)
      expect(invalidates({ service: 'agent', event: sample({ active: true }) })).toBe(active)
      state.snapshot = applyAgentEvents(state.snapshot, [newLimit])
      expect(shallowEqual(before, diagnosticContext(state, taskId))).toBe(false)
    }
  }
})

const ownQueue: QueueDto = {
  queueId: 'own', name: 'Own', isRunning: true, maxConcurrent: 2, speedLimitKbps: 10, uploadLimitKbps: 0,
  defaultSaveDir: '', position: 0, defaultSegments: 4, defaultUserAgent: '',
  scheduleEnabled: false, scheduleStart: '', scheduleStop: '', scheduleDays: 127,
}
const otherQueue = { ...ownQueue, queueId: 'other', name: 'Other' }
const position = (taskId: string, position: number, order = position * 10) => ({ taskId, position, order })
const fullPositions = (...positions: QueuePositionDto[]) => ({ type: 'queuePositionsChanged', positions } as const)

function waitingState() {
  const state = reviewState()
  const daemon = state.snapshot!.daemon
  daemon.tasks = [{ ...daemon.tasks[0]!, status: 0, queueId: ownQueue.queueId }]
  daemon.queues = [ownQueue, otherQueue]
  daemon.queuePositions = [position('first', 1), position('a', 2), position('last', 3)]
  return state
}

test('only a current report opens an editor; field saves do not close the same task’s proxy or queue editor', () => {
  const state = waitingState()
  const daemon = state.snapshot!.daemon
  daemon.tasks = [{ ...daemon.tasks[0], createdAt: '100' }]
  const initial = diagnosticContext(state, 'a')!
  const proxy = openDiagnosticEditor('proxy', initial, () => true)!
  const queue = openDiagnosticEditor('queue', initial, () => true)!
  daemon.config.revision++
  daemon.queues = [{ ...ownQueue, speedLimitKbps: 42 }, otherQueue]
  const changed = diagnosticContext(state, 'a')!
  const current = () => shallowEqual(initial, changed)
  expect(openDiagnosticEditor('proxy', changed, current)).toBeUndefined()
  expect(openDiagnosticEditor('queue', changed, current)).toBeUndefined()
  expect(editorStillOwned(proxy, changed)).toBe(true)
  expect(editorStillOwned(queue, changed)).toBe(true)
  expect(editorStillOwned(queue, { ...changed, queueId: otherQueue.queueId })).toBe(false)
  expect(editorStillOwned(queue, { ...changed, policy: 'absent' })).toBe(false)
  for (const editor of [proxy, queue]) {
    expect(editorStillOwned(editor, null)).toBe(false)
    expect(editorStillOwned(editor, { ...changed, connected: false })).toBe(false)
    expect(editorStillOwned(editor, { ...changed, hello: { ...changed.hello } })).toBe(false)
    expect(editorStillOwned(editor, { ...changed, taskId: 'other' })).toBe(false)
    expect(editorStillOwned(editor, { ...changed, createdAt: undefined })).toBe(false)
    expect(editorStillOwned(editor, { ...changed, createdAt: '101' })).toBe(false)
  }
})

test('queue policy keeps unrelated confirmations and invalidates only the affected task or environment facts', () => {
  const state = waitingState()
  const task = diagnosticContext(state, 'a')!
  const environment = diagnosticContext(state)!
  const positions = state.snapshot!.daemon.queuePositions
  const taskChanged = reviewInvalidator(task, positions)
  const summaryChanged = reviewInvalidator(environment, positions)
  const cases: [QueueDto[], boolean, boolean][] = [
    [[otherQueue, { ...ownQueue, name: 'Renamed', uploadLimitKbps: 30 }], false, false],
    [[ownQueue, { ...otherQueue, maxConcurrent: 3, speedLimitKbps: 20 }], false, false],
    [[ownQueue, { ...otherQueue, isRunning: false }], false, true],
    [[ownQueue, { ...otherQueue, scheduleEnabled: true }], false, true],
    [[ownQueue, { ...otherQueue, speedLimitKbps: 0 }], false, true],
    [[{ ...ownQueue, speedLimitKbps: 20 }, otherQueue], true, false],
    [[{ ...ownQueue, maxConcurrent: 5 }, otherQueue], true, false],
    [[{ ...ownQueue, isRunning: false }, otherQueue], true, true],
    [[{ ...ownQueue, scheduleEnabled: true }, otherQueue], true, true],
    [[otherQueue], true, true],
  ]
  for (const [queues, changesTask, changesSummary] of cases) {
    const event = { type: 'queuesChanged', data: queues } as const
    const engine = { service: 'daemon', event: { type: 'engine', data: { type: 'queuesChanged', queues } } } as const
    const agent = { service: 'agent', event: { type: 'daemon', data: event } } as const
    for (const frame of [agent, engine]) {
      expect(taskChanged(frame)).toBe(changesTask)
      expect(summaryChanged(frame)).toBe(changesSummary)
    }
    state.snapshot = applyAgentEvents(state.snapshot!, [agent.event])
    expect(shallowEqual(task, diagnosticContext(state, 'a'))).toBe(!changesTask)
    expect(shallowEqual(environment, diagnosticContext(state))).toBe(!changesSummary)
  }
})

test('a moved download reviews the original limiter and the destination scheduler independently', () => {
  const state = waitingState()
  const daemon = state.snapshot!.daemon
  daemon.tasks[0]!.status = 1
  const runtime = {
    taskId: 'a', sampleSequence: 7, sampledAtMs: 1, segments: [], totalBytes: 10,
    activeTransfers: 1, connectedPeers: null, parallelismLimit: null, diagnosticLimiterQueueId: ownQueue.queueId,
  }
  daemon.taskRuntime.a = runtime
  state.snapshot = applyAgentEvents(state.snapshot!, [{
    type: 'daemon', data: { type: 'engine', data: { type: 'taskQueueChanged', taskId: 'a', queueId: otherQueue.queueId } },
  }])
  const { select, watch, pending } = reviewProjection('a')
  const before = select(state)!
  const invalidates = watch(before, state)
  const inFlight = pending(before, state)
  const cases: [QueueDto[], boolean][] = [
    [[{ ...ownQueue, isRunning: false, maxConcurrent: 5 }, { ...otherQueue, speedLimitKbps: 40 }], false],
    [[{ ...ownQueue, speedLimitKbps: 20 }, otherQueue], true],
    [[otherQueue], true],
    [[ownQueue, { ...otherQueue, scheduleEnabled: true }], true],
    [[ownQueue, otherQueue], false],
  ]
  for (const [queues, changed] of cases) {
    const event = { type: 'daemon', data: { type: 'queuesChanged', data: queues } } as const
    expect(invalidates({ service: 'agent', event })).toBe(changed)
    expect(inFlight({ service: 'daemon', event: { type: 'engine', data: { type: 'queuesChanged', queues } } })).toBe(changed)
    state.snapshot = applyAgentEvents(state.snapshot!, [event])
    expect(shallowEqual(before, select(state))).toBe(!changed)
  }
  const sample = (sampleSequence: number, diagnosticLimiterQueueId: string | null) => ({
    type: 'daemon', data: { type: 'taskRuntimeChanged', data: { ...runtime, sampleSequence, diagnosticLimiterQueueId } },
  } as const)
  for (const check of [invalidates, inFlight]) {
    expect(check({ service: 'agent', event: sample(6, '') })).toBe(false)
    expect(check({ service: 'agent', event: sample(9, ownQueue.queueId) })).toBe(false)
    expect(check({ service: 'agent', event: sample(8, null) })).toBe(false)
    expect(check({ service: 'agent', event: sample(10, null) })).toBe(true)
  }
  state.snapshot = applyAgentEvents(state.snapshot!, [sample(10, null)])
  expect(shallowEqual(before, select(state))).toBe(false)
  state.snapshot = applyAgentEvents(state.snapshot, [sample(11, '')])
  const global = select(state)!
  const queues = [ownQueue, { ...otherQueue, speedLimitKbps: 80 }]
  expect(watch(global, state)({ service: 'daemon', event: { type: 'queuesChanged', data: queues } })).toBe(false)
  expect(watch(global, state)({ service: 'agent', event: sample(12, otherQueue.queueId) })).toBe(true)
})

test('paused and preparing reviews disregard old runtime bindings and follow the destination queue', () => {
  for (const status of [2, 5]) {
    const state = waitingState()
    const daemon = state.snapshot!.daemon
    daemon.tasks = [{ ...daemon.tasks[0]!, status, queueId: otherQueue.queueId }]
    const runtime = {
      taskId: 'a', sampleSequence: 7, sampledAtMs: 1, segments: [], totalBytes: 10,
      activeTransfers: 0, connectedPeers: 0, parallelismLimit: null, diagnosticLimiterQueueId: ownQueue.queueId,
    }
    daemon.taskRuntime.a = runtime
    const { select, watch } = reviewProjection('a')
    const before = select(state)!
    const invalidates = watch(before, state)
    expect(invalidates({ service: 'daemon', event: { type: 'taskRuntimeChanged', data: { ...runtime, sampleSequence: 8 } } })).toBe(false)
    daemon.queues = [{ ...ownQueue, speedLimitKbps: 20 }, otherQueue]
    expect(invalidates({ service: 'daemon', event: { type: 'queuesChanged', data: daemon.queues } })).toBe(false)
    expect(shallowEqual(before, select(state))).toBe(true)
    daemon.queues = [ownQueue, { ...otherQueue, speedLimitKbps: 20 }]
    expect(invalidates({ service: 'daemon', event: { type: 'queuesChanged', data: daemon.queues } })).toBe(true)
    expect(shallowEqual(before, select(state))).toBe(false)
  }
})

test('reviews distinguish missing, zero and negative bound limits without resetting valid windows', () => {
  const state = waitingState()
  const daemon = state.snapshot!.daemon
  daemon.tasks = [{ ...daemon.tasks[0]!, status: 1, queueId: otherQueue.queueId }]
  daemon.queues = [otherQueue]
  daemon.taskRuntime.a = {
    taskId: 'a', sampleSequence: 7, sampledAtMs: 1, segments: [], totalBytes: 10,
    activeTransfers: 1, connectedPeers: null, parallelismLimit: null, diagnosticLimiterQueueId: ownQueue.queueId,
    diagnosticRates: [100, 120, 110],
  }
  const { select, watch } = reviewProjection('a')
  for (const queues of [[otherQueue, { ...ownQueue, speedLimitKbps: 0 }], [otherQueue, { ...ownQueue, speedLimitKbps: -1 }], [otherQueue]]) {
    const before = select(state)!
    const event = { type: 'daemon', data: { type: 'queuesChanged', data: queues } } as const
    expect(watch(before, state)({ service: 'agent', event })).toBe(true)
    state.snapshot = applyAgentEvents(state.snapshot!, [event])
    expect(shallowEqual(before, select(state))).toBe(false)
    expect(state.snapshot.daemon.taskRuntime.a?.diagnosticRates).toEqual([100, 120, 110])
  }
})

test('retry after failure and a queue move follows the new queue before a fresh runtime arrives', () => {
  const state = waitingState()
  const daemon = state.snapshot!.daemon
  const active = { ...daemon.tasks[0]!, status: 1 }
  daemon.tasks = [active]
  const quiet = {
    taskId: 'a', sampleSequence: 7, sampledAtMs: 1, segments: [], totalBytes: 10,
    activeTransfers: 0, connectedPeers: 0, parallelismLimit: null, diagnosticLimiterQueueId: ownQueue.queueId,
  }
  daemon.taskRuntime.a = quiet
  state.snapshot = applyAgentEvents(state.snapshot!, [
    { type: 'daemon', data: { type: 'taskChanged', data: { ...active, status: 4 } } },
    { type: 'daemon', data: { type: 'engine', data: { type: 'taskQueueChanged', taskId: 'a', queueId: otherQueue.queueId } } },
  ])
  expect(state.snapshot.daemon.taskRuntime.a?.diagnosticLimiterQueueId).toBeNull()
  const { select, watch } = reviewProjection('a')
  const failed = select(state)!
  const late = { type: 'daemon', data: { type: 'taskRuntimeChanged', data: { ...quiet, sampleSequence: 8, activeTransfers: 1 } } } as const
  expect(watch(failed, state)({ service: 'agent', event: late })).toBe(false)
  state.snapshot = applyAgentEvents(state.snapshot, [late, {
    type: 'daemon', data: { type: 'engine', data: {
      type: 'taskProgress', taskId: 'a', status: 1, downloadedBytes: 1, totalBytes: 10, speed: 0, fileName: '',
      saveDir: '', uploadSpeed: 0, url: '', errorMessage: '', uploadedBytes: 0, seedingStatus: 0, seedingMessage: '', seedingTimeSecs: 0,
    } },
  }])
  const retry = select(state)!
  expect(retry.status).toBe(1)
  expect(retry.limiterId).toBe(otherQueue.queueId)
  const invalidates = watch(retry, state)
  expect(invalidates({ service: 'daemon', event: { type: 'queuesChanged', data: [{ ...ownQueue, speedLimitKbps: 20 }, otherQueue] } })).toBe(false)
  expect(invalidates({ service: 'daemon', event: { type: 'queuesChanged', data: [ownQueue, { ...otherQueue, speedLimitKbps: 20 }] } })).toBe(true)
})

test('queue migration and indirect rank changes survive coalesced A → B → A, unlike unrelated order changes', () => {
  const state = waitingState()
  const before = diagnosticContext(state, 'a')!
  const positions = state.snapshot!.daemon.queuePositions
  const invalidates = reviewInvalidator(before, positions)
  const environment = reviewInvalidator(diagnosticContext(state)!, positions)
  const move = (queueId: string) => ({ type: 'daemon', data: { type: 'engine', data: { type: 'taskQueueChanged', taskId: 'a', queueId } } } as const)
  const delta = (removed: string[], added: { taskId: string; order: number }[]) => ({
    type: 'daemon', data: { type: 'engine', data: { type: 'queueOrderChanged', removed, added } },
  } as const)
  const replace = { type: 'daemon', data: { type: 'engine', data: fullPositions(position('new', 1), position('a', 2), position('last', 3)) } } as const
  for (const event of [replace, delta(['new'], [{ taskId: 'next', order: 15 }]), delta(['last'], [])]) {
    state.snapshot = applyAgentEvents(state.snapshot!, [event])
    expect(shallowEqual(before, diagnosticContext(state, 'a'))).toBe(true)
    expect(invalidates({ service: 'agent', event })).toBe(false)
    expect(environment({ service: 'agent', event })).toBe(false)
  }
  for (const batch of [
    [delta(['next'], []), delta([], [{ taskId: 'next', order: 15 }])],
    [move('other'), move('own')],
  ]) {
    state.snapshot = applyAgentEvents(state.snapshot!, batch)
    expect(shallowEqual(before, diagnosticContext(state, 'a'))).toBe(true)
    const changes = batch.map((event) => invalidates({ service: 'agent', event }))
    expect(changes).toEqual([true, false])
    expect(batch.some((event) => environment({ service: 'agent', event }))).toBe(false)
  }
  const removed = fullPositions(position('next', 1))
  expect(invalidates({ service: 'daemon', event: { type: 'engine', data: removed } })).toBe(true)
  state.snapshot = applyAgentEvents(state.snapshot!, [{ type: 'daemon', data: { type: 'engine', data: removed } }])
  expect(shallowEqual(before, diagnosticContext(state, 'a'))).toBe(false)
})

test('a burst behind the reviewed task indexes the queue once, then only crossings affect rank', () => {
  const state = waitingState()
  const daemon = state.snapshot!.daemon
  let reads = 0
  const positions = Array.from({ length: 1024 }, (_, index) => ({
    taskId: index === 512 ? 'a' : `row-${index}`,
    position: index + 1,
    get order() { reads++; return index - 512 },
  }))
  daemon.queuePositions = positions
  const invalidates = reviewInvalidator(diagnosticContext(state, 'a')!, positions)
  const change = (removed: string[], added: { taskId: string; order: number }[]) => invalidates({
    service: 'daemon', event: { type: 'engine', data: { type: 'queueOrderChanged', removed, added } },
  })
  for (let i = 0; i < 64; i++) {
    expect(change([`row-${513 + i}`], [{ taskId: `tail-${i}`, order: 1000 + i }])).toBe(false)
  }
  expect(reads).toBeLessThanOrEqual(positions.length * 2)
  expect(change([], [{ taskId: 'tail-0', order: -900 }, { taskId: 'tail-0', order: 900 }])).toBe(false)
  expect(change(['row-0'], [{ taskId: 'tail-1', order: -901 }])).toBe(false)
  expect(change([], [{ taskId: 'tail-1', order: 901 }])).toBe(true)
  expect(change([], [{ taskId: 'tail-1', order: -901 }])).toBe(false)
  expect(change(['a'], [])).toBe(true)
  expect(change([], [{ taskId: 'a', order: 0 }])).toBe(false)
})

test('a waiting task with no published rank invalidates only when it enters the queue', () => {
  const state = waitingState()
  const positions = [position('other', 1)]
  state.snapshot!.daemon.queuePositions = positions
  const invalidates = reviewInvalidator(diagnosticContext(state, 'a')!, positions)
  const enqueue = (taskId: string, order: number) => invalidates({
    service: 'daemon', event: { type: 'engine', data: { type: 'queueOrderChanged', removed: [], added: [{ taskId, order }] } },
  })
  expect(enqueue('unrelated', 20)).toBe(false)
  expect(enqueue('a', 30)).toBe(true)
})

test('a fresh request observes a hidden rank returning to its scheduled baseline before the reply', () => {
  const state = waitingState()
  const { select, watch, pending } = reviewProjection('a')
  const before = select(state)!
  const old = watch(before, state, [{ ...queued, code: 'scheduled' }])
  const first = { type: 'daemon', data: { type: 'engine', data: fullPositions(position('a', 1)) } } as const
  state.snapshot = applyAgentEvents(state.snapshot!, [first])
  expect(old({ service: 'agent', event: first })).toBe(false)
  const inFlight = pending(before, state)
  const back = { type: 'daemon', data: { type: 'engine', data: fullPositions(position('front', 1), position('a', 2)) } } as const
  state.snapshot = applyAgentEvents(state.snapshot!, [back])
  expect(shallowEqual(before, select(state))).toBe(true)
  expect(inFlight({ service: 'agent', event: back })).toBe(true)
})

test('rank changes matter only while the agent can display a waiting position', () => {
  for (const mode of ['waiting', 'scheduled', 'stopped', 'selecting', 'downloading']) {
    const state = waitingState()
    const daemon = state.snapshot!.daemon
    const task = daemon.tasks[0]!
    if (mode === 'downloading') task.status = 1
    // The client clock disagrees with the host in both directions.
    task.properties = { scheduledAt: mode === 'scheduled' ? 1 : 4_102_444_800, authRef: '', downloadLimitBps: 0, userAgent: '', category: '', tags: [] }
    if (mode === 'stopped') daemon.queues = [{ ...ownQueue, isRunning: false }]
    if (mode === 'selecting') daemon.pendingSelections = [{ requestId: 'q1', taskId: 'a', deadlineUnixMs: 1234, defaultChoice: { kind: 'cancelled' }, kind: { type: 'bt', files: [] } }]
    const { select, watch } = reviewProjection('a')
    const before = select(state)!
    const invalidates = watch(before, state, [{ ...queued, code: mode === 'waiting' ? 'queuePosition' : mode }])
    const event = { type: 'daemon', data: { type: 'engine', data: fullPositions(position('a', 1)) } } as const
    state.snapshot = applyAgentEvents(state.snapshot!, [event])
    expect(invalidates({ service: 'agent', event })).toBe(mode === 'waiting')
    expect(shallowEqual(before, select(state))).toBe(mode !== 'waiting')
    if (mode === 'scheduled') {
      expect(invalidates({ service: 'daemon', event: { type: 'queuesChanged', data: [{ ...ownQueue, maxConcurrent: 4 }] } })).toBe(true)
      watch(before, state, [queued])
      expect(shallowEqual(before, select(state))).toBe(false)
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
  const invalidates = reviewInvalidator(before, [])
  expect(invalidates({ service: 'agent', event: progress('') })).toBe(false)
  expect(invalidates({ service: 'daemon', event: progress('/task').data })).toBe(false)
  expect(invalidates({ service: 'agent', event: progress('', 2) })).toBe(true)
  expect(invalidates({ service: 'agent', event: progress('/other') })).toBe(true)
  expect(reviewInvalidator(diagnosticContext(state)!, [])({ service: 'agent', event: progress('/other') })).toBe(false)
})

test('remote throttle round trips retire both task and environment reviews without a game mode event', () => {
  for (const task of [undefined, 'a']) {
    const state = reviewState()
    const context = diagnosticContext(state, task)!
    const observe = reviewInvalidator(context, [])
    const stats = (downloadPolicyEpoch: number) => ({
      type: 'runtimeStatsChanged', data: { ...state.snapshot!.daemon.runtimeStats, totalDownloadBps: 512, downloadPolicyEpoch },
    } as const)
    expect(observe({ service: 'daemon', event: stats(0) })).toBe(false)
    const change = { type: 'daemon', data: stats(1) } as const
    const release = { type: 'daemon', data: stats(2) } as const
    expect(observe({ service: 'agent', event: change })).toBe(true)
    state.snapshot = applyAgentEvents(state.snapshot!, [change, release])
    const fresh = diagnosticContext(state, task)!
    expect(shallowEqual(context, fresh)).toBe(false)
    expect(reviewInvalidator(fresh, [])({ service: 'agent', event: release })).toBe(false)
  }
})

test('environment directory rechecks follow the default directory, not a selected task directory', () => {
  const state = reviewState()
  const environment = diagnosticContext(state)!
  const task = diagnosticContext(state, 'a')!
  const event = { type: 'runtimeStatsChanged', data: { ...state.snapshot!.daemon.runtimeStats, saveDir: '/other' } } as const
  expect(reviewInvalidator(environment, [])({ service: 'daemon', event })).toBe(true)
  expect(reviewInvalidator(task, [])({ service: 'daemon', event })).toBe(false)
  state.snapshot = applyAgentEvents(state.snapshot!, [{ type: 'daemon', data: event }])
  expect(diagnosticContext(state)?.destination).toBe('/other')
  expect(shallowEqual(task, diagnosticContext(state, 'a'))).toBe(true)
})

test('interleaved resolutions retire only the report that owned the request before reduction', () => {
  const state = reviewState()
  const daemon = state.snapshot!.daemon
  const request = (taskId: string, requestId: string): typeof daemon.pendingSelections[number] => ({
    taskId, requestId, deadlineUnixMs: 1234, defaultChoice: { kind: 'cancelled' }, kind: { type: 'bt', files: [] },
  })
  const resolved = (requestId: string) => ({
    service: 'agent', event: { type: 'daemon', data: { type: 'selectionResolved', data: { requestId } } },
  } as const)
  daemon.pendingSelections = [request('a', 'a1'), request('b', 'b1'), request('a', 'a2')]
  const a = reviewProjection('a')
  const b = reviewProjection('b')
  const changesA = a.watch(a.select(state)!, state)
  const changesB = b.pending(b.select(state)!, state)
  daemon.pendingSelections = [daemon.pendingSelections[0]]
  expect(changesA(resolved('b1'))).toBe(false)
  expect(changesB(resolved('b1'))).toBe(true)
  expect(changesA(resolved('a2'))).toBe(true)
  const fresh = a.watch(a.select(state)!, state)
  expect(fresh(resolved('a2'))).toBe(false)
  expect(fresh(resolved('a1'))).toBe(true)
  expect(reviewInvalidator(diagnosticContext(state)!, [])(resolved('a1'))).toBe(false)
})

test('selection is bound to the selected task and a unique request, not the first waiting task', () => {
  const state = reviewState()
  const daemon = state.snapshot!.daemon
  const request: typeof daemon.pendingSelections[number] = {
    requestId: 'q1', taskId: 'a', deadlineUnixMs: 1234, defaultChoice: { kind: 'cancelled' }, kind: { type: 'bt', files: [] },
  }
  daemon.pendingSelections = [{ ...request, taskId: 'another', requestId: 'other' }, request]
  const projected = diagnosticContext(state, 'a')!
  expect(projected.selection?.requestId).toBe('q1')
  daemon.pendingSelections = [...daemon.pendingSelections, { ...request, requestId: 'q2' }]
  expect(diagnosticContext(state, 'a')?.selection).toBeUndefined()
  daemon.pendingSelections = [daemon.pendingSelections[2]]
  expect(shallowEqual(projected, diagnosticContext(state, 'a'))).toBe(false)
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
  const other = reviewInvalidator(diagnosticContext(state, 'b')!, [])
  expect(reviewInvalidator(diagnosticContext(state, 'a')!, [])(event)).toBe(true)
  expect(other(event)).toBe(false)
  expect(other({ service: 'agent', event: { type: 'sessionChanged', data: null } })).toBe(true)
})

test('speed changes keep a report, while dequeue, route, selection, generation and policy changes invalidate it', () => {
  const task = { taskId: 'one', status: 0, autoRoute: 'direct', createdAt: '100', downloadedBytes: 10 } as TaskDto
  const state = {
    connection: { phase: 'ready' }, hello: { instanceId: 'server' },
    snapshot: { daemonConnected: true, daemon: { config: { revision: 1 }, runtimeStats: {}, tasks: [task], taskRuntime: {}, pendingSelections: [], queues: [], queuePositions: [] } },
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
