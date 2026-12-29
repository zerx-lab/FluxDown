import type { TFunction } from '../i18n/types'
import type { AgentSnapshot, DownloadDiagnosticFinding, DownloadDiagnosticReport, GameModeStatusDto, QueueDto, QueueOrderEntryDto, QueuePositionDto, ServiceEvent, ServiceHello, TaskDto } from './rpc/protocol'
import type { RpcState } from './rpc/store'
import { tablesLoading, taskById } from './rpc/apply'
import { TASK_STATUS } from './rpc/protocol/task'
import { validFinding } from './downloadGuidance'

function gameDownloadLimit(mode?: GameModeStatusDto): number {
  return mode?.active ? mode.effectiveDownloadLimitBytes ?? 0 : 0
}

// Projections replace these arrays immutably. Cache just the selected scope, not an index
// of every task, so ordinary progress samples never walk either queue table.
const policies = new WeakMap<QueueDto[], { queueId?: string; limiterId?: string; key: string; stopped: boolean; speed: number | undefined }>()
const ranks = new WeakMap<readonly QueuePositionDto[], { taskId: string; rank: number }>()

function queuePolicy(queues: QueueDto[], queueId?: string, limiterId = queueId) {
  const cached = policies.get(queues)
  if (cached && cached.queueId === queueId && cached.limiterId === limiterId) return cached
  let policy
  if (queueId === undefined) {
    let stopped = 0, limited = 0, scheduled = 0
    for (const queue of queues) {
      if (!queue.isRunning) stopped++
      if (queue.speedLimitKbps > 0) limited++
      if (queue.scheduleEnabled) scheduled++
    }
    policy = { key: `${stopped}:${limited}:${scheduled}`, stopped: false, speed: undefined }
  } else {
    const queue = queueId ? queues.find((item) => item.queueId === queueId) : undefined
    // Moving a running task changes scheduling immediately, but not its live limiter.
    const limiter = limiterId === queueId ? queue : limiterId ? queues.find((item) => item.queueId === limiterId) : undefined
    policy = {
      queueId, limiterId, stopped: queue?.isRunning === false,
      key: queue ? `${queue.isRunning}:${queue.scheduleEnabled}:${queue.maxConcurrent}` : 'absent',
      speed: limiter?.speedLimitKbps,
    }
  }
  policies.set(queues, policy)
  return policy
}

function queueRank(positions: readonly QueuePositionDto[], taskId: string): number {
  const cached = ranks.get(positions)
  if (cached?.taskId === taskId) return cached.rank
  const position = positions.find((entry) => entry.taskId === taskId)?.position
  const rank = position && position > 0 ? position : 0
  ranks.set(positions, { taskId, rank })
  return rank
}

/** Only the authenticated agent's daemon owns these ids. Remote task projections are not eligible. */
export function diagnosticContext(state: RpcState, taskId?: string, scheduledRank?: number) {
  const { snapshot, hello, connection } = state
  if (connection.phase !== 'ready' || !snapshot || !hello) return null
  const { daemon } = snapshot
  const task = taskId ? taskById(daemon.tasks, taskId) : undefined
  const runtime = taskId ? daemon.taskRuntime[taskId] : undefined
  const fragments = runtime?.hlsFragments
  let selection: typeof daemon.pendingSelections[number] | undefined
  if (taskId) {
    for (const request of daemon.pendingSelections) {
      if (request.taskId !== taskId) continue
      if (selection) {
        // The report identifies a task, not which of two requests it means.
        selection = undefined
        break
      }
      selection = request
    }
  }
  const bound = task?.status === TASK_STATUS.downloading ? runtime?.diagnosticLimiterQueueId : undefined
  const limiterId = taskId ? bound ?? task?.queueId ?? '' : undefined
  const policy = queuePolicy(daemon.queues, taskId ? task?.queueId ?? '' : undefined, limiterId)
  // Match the agent's waiting branch. Zero means waiting without a published rank;
  // undefined means rank cannot affect this report at all.
  const rank = taskId && task?.status === TASK_STATUS.pending && !selection && !policy.stopped && daemon.queueTotal === undefined
    ? scheduledRank ?? queueRank(daemon.queuePositions, taskId) : undefined
  // Do not invalidate on ordinary speed or byte samples. Include all scope transitions
  // visible in the projection; the agent also checks its authoritative generation.
  return {
    hello, session: snapshot.session, connected: snapshot.daemonConnected,
    loading: tablesLoading(daemon), config: daemon.config.revision, policy: policy.key,
    limiterId, queueSpeed: policy.speed, rank, gameLimit: gameDownloadLimit(snapshot.gameMode),
    downloadPolicyEpoch: daemon.runtimeStats.downloadPolicyEpoch ?? 0,
    taskId, createdAt: task?.createdAt, status: task?.status, seeding: task?.seedingStatus,
    fileName: task?.fileName, fileMissing: task?.fileMissing, queueId: task?.queueId,
    route: task?.autoRoute, proxy: task?.proxyUrl, destination: taskId ? task?.saveDir : daemon.runtimeStats.saveDir, url: task?.url,
    method: task?.requestMethod, auth: task?.properties?.authRef, scheduled: task?.properties?.scheduledAt,
    limit: task?.properties?.downloadLimitBps, btLimit: task?.btDownloadLimitBps,
    error: task?.errorMessage, failure: task?.offlineFailureRevision,
    merging: !!fragments && fragments.total > 0 && fragments.written === fragments.total,
    selection,
  }
}

interface EditorScope {
  hello: ServiceHello
  session: AgentSnapshot['session']
  taskId: string | undefined
  createdAt: string | undefined
  queueId: string | undefined
  connected: boolean
  loading: boolean
  policy: string
}

export type DiagnosticEditor = Pick<EditorScope, 'hello' | 'session'> & { taskId: string; createdAt: string } &
  ({ kind: 'proxy' } | { kind: 'queue'; queueId: string })

/** A report authorizes opening, not the lifetime of an already mounted editor.
 * A field save invalidates the report, but not the owner of the remaining fields. */
export function openDiagnosticEditor(kind: DiagnosticEditor['kind'], scope: EditorScope | null, current: () => boolean): DiagnosticEditor | undefined {
  if (!scope?.connected || scope.loading || !scope.taskId || !scope.createdAt || !current()) return
  const { hello, session, taskId, createdAt, queueId } = scope
  if (kind === 'proxy') return { kind, hello, session, taskId, createdAt }
  if (queueId && scope.policy !== 'absent') return { kind, hello, session, taskId, createdAt, queueId }
}

export function editorStillOwned(editor: DiagnosticEditor, scope: EditorScope | null) {
  return !!scope?.connected && !scope.loading && editor.hello === scope.hello && editor.session === scope.session
    && editor.taskId === scope.taskId && editor.createdAt === scope.createdAt
    && (editor.kind === 'proxy' || (editor.queueId === scope.queueId && scope.policy !== 'absent'))
}

interface ReviewScope {
  taskId: string | undefined
  selection?: { requestId: string }
  status: number | undefined
  destination: string | undefined
  gameLimit: number
  downloadPolicyEpoch: number
  queueId: string | undefined
  limiterId: string | undefined
  queueSpeed: number | undefined
  policy: string
  rank: number | undefined
}

/** The publisher keeps the order key of every retained task stable. Index once on
 * the first delta, then count only changes on the near side of the reviewed task. */
class ReviewRank {
  private orders?: Map<string, number>
  private rank: number

  constructor(private readonly taskId: string, private positions: readonly QueuePositionDto[]) {
    this.rank = queueRank(positions, taskId)
  }

  replace(positions: readonly QueuePositionDto[]) {
    this.positions = positions
    this.orders = undefined
    this.rank = queueRank(positions, this.taskId)
    return this.rank
  }

  update(removed: readonly string[], added: readonly QueueOrderEntryDto[]) {
    if (!this.orders) {
      this.orders = new Map()
      for (const entry of this.positions) this.orders.set(entry.taskId, entry.order)
      this.positions = []
    }
    const orders = this.orders
    const target = orders.get(this.taskId)
    for (const id of removed) {
      const old = orders.get(id)
      if (target !== undefined && old !== undefined && old < target) this.rank--
      orders.delete(id)
    }
    for (const { taskId, order } of added) {
      const old = orders.get(taskId)
      if (target !== undefined) {
        if (old !== undefined && old < target) this.rank--
        if (order < target) this.rank++
      }
      orders.set(taskId, order)
    }
    const next = orders.get(this.taskId)
    if (next === undefined) this.rank = 0
    else if (next !== target) {
      // A newly enqueued target has no previous rank to adjust.
      this.rank = 1
      for (const order of orders.values()) if (order < next) this.rank++
    }
    return this.rank
  }
}

/** Compare every frame with the original review, not the final projection of a coalesced batch. */
export function reviewInvalidator(
  context: ReviewScope, initialPositions: readonly QueuePositionDto[], sequence = 0,
  selections: readonly { taskId: string, requestId: string }[] = [],
) {
  const cursor = context.rank !== undefined && context.taskId ? new ReviewRank(context.taskId, initialPositions) : undefined
  // A unique selection is already captured in context. For ambiguous tasks
  // retain only their IDs, not other tasks' file lists or credentials.
  const selectionId = context.selection?.requestId
  let otherIds: string[] | undefined
  if (context.taskId && selectionId === undefined) {
    for (const request of selections) {
      if (request.taskId === context.taskId) (otherIds ??= []).push(request.requestId)
    }
  }
  return (frame: ServiceEvent) => {
    const event = frame.service === 'daemon' ? frame.event : frame.event.type === 'daemon' ? frame.event.data : undefined
    if (event?.type === 'selectionResolved') {
      // Keep the original IDs even if the reducer already removed the request.
      // Multiple requests suppress the action, but each still belongs to this report.
      const id = event.data.requestId
      return selectionId === id || otherIds?.includes(id) === true
    }
    if (event?.type === 'taskRuntimeChanged') {
      const runtime = event.data
      if (runtime.taskId !== context.taskId || context.status !== TASK_STATUS.downloading) return false
      if (sequence !== 0 && runtime.sampleSequence <= sequence) return false
      sequence = runtime.sampleSequence
      return (runtime.diagnosticLimiterQueueId ?? context.queueId ?? '') !== context.limiterId
    }
    return invalidatesReview(frame, context, cursor)
  }
}

/** Only the host knows whether the scheduled time has passed. Pin the original rank
 * while the report hides it; changes to the queue policy and task still count. */
export function reviewProjection(taskId?: string) {
  let scheduledRank: number | undefined
  function observe(context: ReviewScope, state: RpcState) {
    const daemon = state.snapshot?.daemon
    return reviewInvalidator(context, daemon?.queuePositions ?? [],
      taskId ? daemon?.taskRuntime[taskId]?.sampleSequence : undefined, daemon?.pendingSelections)
  }
  return {
    select: (state: RpcState) => diagnosticContext(state, taskId, scheduledRank),
    // A new host report can start displaying a previously hidden rank. Track
    // deltas against the live rank, not the pinned identity of the old report.
    pending(context: ReviewScope, state: RpcState) {
      const current = diagnosticContext(state, taskId)
      return observe(current ?? context, state)
    },
    watch(context: ReviewScope, state: RpcState, findings?: readonly DownloadDiagnosticFinding[]) {
      scheduledRank = context.rank !== undefined && findings?.some((item) => item.code === 'scheduled') ? context.rank : undefined
      return observe(scheduledRank === undefined ? context : { ...context, rank: undefined }, state)
    },
  }
}

function queuePolicyChanged(queues: QueueDto[], context: ReviewScope) {
  const policy = queuePolicy(queues, context.taskId ? context.queueId ?? '' : undefined, context.limiterId)
  return policy.key !== context.policy || policy.speed !== context.queueSpeed
}

function invalidatesReview(frame: ServiceEvent, context: ReviewScope, cursor?: ReviewRank) {
  const { taskId, status, destination, gameLimit, queueId, rank } = context
  if (frame.service === 'agent' && frame.event.type !== 'daemon') {
    if (frame.event.type === 'gameModeChanged') return gameDownloadLimit(frame.event.data) !== gameLimit
    return frame.event.type === 'sessionRevoked' || frame.event.type === 'sessionChanged'
      || frame.event.type === 'daemonSnapshotReplaced' || frame.event.type === 'daemonConnectionChanged'
  }
  const event = frame.service === 'daemon' ? frame.event : frame.event.type === 'daemon' ? frame.event.data : undefined
  switch (event?.type) {
    case 'snapshotReplaced': case 'tablesReloading': case 'configChanged': return true
    case 'queuesChanged': return queuePolicyChanged(event.data, context)
    case 'runtimeStatsChanged':
      return (event.data.downloadPolicyEpoch ?? 0) !== context.downloadPolicyEpoch
        || (!taskId && event.data.saveDir !== destination)
    case 'selectionPending': case 'taskChanged': case 'taskDeleted': return event.data.taskId === taskId
    case 'tasksChanged': return !!taskId && event.data.some((task) => task.taskId === taskId)
    case 'tasksDeleted': return !!taskId && event.data.taskIds.includes(taskId)
    case 'engine': {
      const message = event.data
      switch (message.type) {
        case 'tasksSnapshot': return true
        case 'queuesChanged': return queuePolicyChanged(message.queues, context)
        case 'taskQueueChanged': return message.taskId === taskId && message.queueId !== queueId
        case 'queuePositionsChanged': return !!cursor && cursor.replace(message.positions) !== rank
        case 'queueOrderChanged': return !!cursor && cursor.update(message.removed, message.added) !== rank
        case 'taskRouteChanged': return message.taskId === taskId
        case 'taskProgress': return message.taskId === taskId
          && (message.status !== status || (message.saveDir !== '' && message.saveDir !== destination))
        default: return false
      }
    }
    default: return false
  }
}

export function taskDisplayName(task: Pick<TaskDto, 'fileName'>, fallback: string): string {
  const name = task.fileName
  return !name.trim() || /(?:\b[a-z][a-z0-9+.-]*:\/\/|magnet:|data:|blob:|[?&]\w+=)/i.test(name) ? fallback : name
}

/** Unknown codes never supply labels, actions, or bytes to export. Use the local catalog as the allowlist. */
export function knownFinding(t: TFunction, code: string): boolean {
  if (typeof code !== 'string' || !/^[A-Za-z0-9_]{1,48}$/.test(code)) return false
  const key = `downloadDiag_${code}`
  return t(key) !== key
}

export function safeDiagnosticSummary(t: TFunction, report: DownloadDiagnosticReport): string {
  const codes: string[] = []
  for (const { code } of report.findings) {
    if (knownFinding(t, code)) codes.push(code)
    if (codes.length === 64) break
  }
  return codes.join('\n')
}

/** Keep a failed write as the comparison baseline across passive snapshots, which never perform a write. */
export function recheckBaseline(t: TFunction, previous: DownloadDiagnosticFinding | undefined, findings: readonly DownloadDiagnosticFinding[]) {
  const failedWrite = findings.find((item) => item.code === 'directoryFailed' && validFinding(item))
  if (failedWrite) return failedWrite
  if (previous?.code === 'directoryFailed' && recheckOutcome(previous, findings) === 'webDiagUnverified') return previous
  return findings.find((item) => (item.level === 'error' || item.level === 'warning' ||
    ['queued', 'queuePosition', 'scheduled', 'paused'].includes(item.code)) && validFinding(item) && knownFinding(t, item.code))
}

/** The absence of a previous finding alone is not evidence of recovery. */
export function recheckOutcome(previous: DownloadDiagnosticFinding, findings: readonly DownloadDiagnosticFinding[]): string {
  if (!validFinding(previous) || !findings.length || !validFinding(findings[0])) return 'webDiagUnverified'
  if (findings.some((item) => item.code === previous.code && validFinding(item)
    && (item.code !== 'httpStatus' || item.value === previous.value))) return 'webDiagPersists'
  const positive = findings.some((item) => {
    if (!validFinding(item) || (item.level !== 'ok' && item.level !== 'info')) return false
    switch (previous.code) {
      case 'directoryFailed': return item.code === 'directoryOk' && item.level === 'ok'
      case 'hostOffline': return item.code === 'hostConnected'
      case 'queued': case 'queuePosition': case 'queueStopped': case 'scheduled': case 'selectionPending': case 'paused':
        return item.code === 'downloading' || item.code === 'completed' || item.code === 'seeding'
      case 'failed': case 'ioFailure': case 'checksumMismatch': case 'rangeFailure':
        return item.code === 'completed'
      default: return false
    }
  })
  return positive ? 'webDiagResolved' : 'webDiagUnverified'
}

export function recheckMessage(t: TFunction, outcome: string, previous: DownloadDiagnosticFinding): string {
  // Only repeat unchanged evidence. A previous rank or observation isn't the current one.
  if (outcome !== 'webDiagPersists' || previous.code !== 'httpStatus' || !validFinding(previous)) return t(outcome)
  return `${t(outcome)} · ${t(`downloadDiag_${previous.code}`, { value: previous.value ?? '—' })}`
}
