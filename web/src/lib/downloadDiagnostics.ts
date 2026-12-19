import type { TFunction } from '../i18n'
import type { DownloadDiagnosticFinding, DownloadDiagnosticReport, GameModeStatusDto, QueueDto, QueuePositionDto, RpcState, ServiceEvent, TaskDto } from './rpc'
import { applyQueueOrder, tablesLoading, taskById } from './rpc/apply'
import { TASK_STATUS } from './rpc/protocol/task'

function gameDownloadLimit(mode?: GameModeStatusDto): number {
  return mode?.active ? mode.effectiveDownloadLimitBytes ?? 0 : 0
}

// Projections replace these arrays immutably. Cache just the selected scope, not an index
// of every task, so ordinary progress samples never walk either queue table.
const policies = new WeakMap<QueueDto[], { queueId?: string; key: string; stopped: boolean }>()
const ranks = new WeakMap<readonly QueuePositionDto[], { taskId: string; rank: number }>()

function queuePolicy(queues: QueueDto[], queueId?: string) {
  const cached = policies.get(queues)
  if (cached && cached.queueId === queueId) return cached
  let policy
  if (queueId === undefined) {
    let stopped = 0, limited = 0, scheduled = 0
    for (const queue of queues) {
      if (!queue.isRunning) stopped++
      if (queue.speedLimitKbps > 0) limited++
      if (queue.scheduleEnabled) scheduled++
    }
    policy = { key: `${stopped}:${limited}:${scheduled}`, stopped: false }
  } else {
    const queue = queueId ? queues.find((item) => item.queueId === queueId) : undefined
    policy = {
      queueId, stopped: queue?.isRunning === false,
      key: queue ? `${queue.isRunning}:${queue.scheduleEnabled}:${queue.maxConcurrent}:${queue.speedLimitKbps}` : 'absent',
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
  const fragments = taskId ? daemon.taskRuntime[taskId]?.hlsFragments : undefined
  const selection = taskId ? daemon.pendingSelections.find((request) => request.taskId === taskId) : undefined
  const policy = queuePolicy(daemon.queues, taskId ? task?.queueId ?? '' : undefined)
  // Match the agent's waiting branch. Zero means waiting without a published rank;
  // undefined means rank cannot affect this report at all.
  const rank = taskId && task?.status === TASK_STATUS.pending && !selection && !policy.stopped && daemon.queueTotal === undefined
    ? scheduledRank ?? queueRank(daemon.queuePositions, taskId) : undefined
  // Do not invalidate on ordinary speed or byte samples. Include all scope transitions
  // visible in the projection; the agent also checks its authoritative generation.
  return {
    hello, session: snapshot.session, connected: snapshot.daemonConnected,
    loading: tablesLoading(daemon), config: daemon.config.revision, policy: policy.key,
    rank, gameLimit: gameDownloadLimit(snapshot.gameMode),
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

interface ReviewScope {
  taskId: string | undefined
  status: number | undefined
  destination: string | undefined
  gameLimit: number
  queueId: string | undefined
  policy: string
  rank: number | undefined
}

/** Compare every frame with the original review, not the final projection of a coalesced batch. */
export function reviewInvalidator(context: ReviewScope, initialPositions: readonly QueuePositionDto[]) {
  const cursor = { positions: context.rank === undefined ? undefined : initialPositions }
  return (frame: ServiceEvent) => invalidatesReview(frame, context, cursor)
}

/** Only the host knows whether the scheduled time has passed. Pin the original rank
 * while the report hides it; changes to the queue policy and task still count. */
export function reviewProjection(taskId?: string) {
  let scheduledRank: number | undefined
  return {
    select: (state: RpcState) => diagnosticContext(state, taskId, scheduledRank),
    // A new host report can start displaying a previously hidden rank. Track
    // deltas against the live rank, not the pinned identity of the old report.
    pending(context: ReviewScope, state: RpcState) {
      const current = diagnosticContext(state, taskId)
      return reviewInvalidator(current ?? context, state.snapshot?.daemon.queuePositions ?? [])
    },
    watch(context: ReviewScope, state: RpcState, findings?: readonly DownloadDiagnosticFinding[]) {
      scheduledRank = context.rank !== undefined && findings?.some((item) => item.code === 'scheduled') ? context.rank : undefined
      return reviewInvalidator(scheduledRank === undefined ? context : { ...context, rank: undefined },
        state.snapshot?.daemon.queuePositions ?? [])
    },
  }
}

function invalidatesReview(frame: ServiceEvent, context: ReviewScope, cursor: { positions?: readonly QueuePositionDto[] }) {
  const { taskId, status, destination, gameLimit, queueId, rank } = context
  if (frame.service === 'agent' && frame.event.type !== 'daemon') {
    if (frame.event.type === 'gameModeChanged') return gameDownloadLimit(frame.event.data) !== gameLimit
    return frame.event.type === 'sessionRevoked' || frame.event.type === 'sessionChanged'
      || frame.event.type === 'daemonSnapshotReplaced' || frame.event.type === 'daemonConnectionChanged'
  }
  const event = frame.service === 'daemon' ? frame.event : frame.event.type === 'daemon' ? frame.event.data : undefined
  switch (event?.type) {
    case 'snapshotReplaced': case 'tablesReloading': case 'configChanged': return true
    case 'queuesChanged': return queuePolicy(event.data, taskId ? queueId ?? '' : undefined).key !== context.policy
    case 'runtimeStatsChanged': return !taskId && event.data.saveDir !== destination
    case 'selectionPending': case 'taskChanged': case 'taskDeleted': return event.data.taskId === taskId
    case 'selectionResolved': return taskId !== undefined
    case 'tasksChanged': return !!taskId && event.data.some((task) => task.taskId === taskId)
    case 'tasksDeleted': return !!taskId && event.data.taskIds.includes(taskId)
    case 'engine': {
      const message = event.data
      switch (message.type) {
        case 'tasksSnapshot': return true
        case 'queuesChanged': return queuePolicy(message.queues, taskId ? queueId ?? '' : undefined).key !== context.policy
        case 'taskQueueChanged': return message.taskId === taskId && message.queueId !== queueId
        case 'queuePositionsChanged': case 'queueOrderChanged':
          if (!cursor.positions || !taskId) return false
          // Even an unchanged rank can have different predecessors for the next delta.
          cursor.positions = message.type === 'queuePositionsChanged' ? message.positions
            : applyQueueOrder(cursor.positions, message.removed, message.added)
          return queueRank(cursor.positions, taskId) !== rank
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

/** A layer describes evidence, not the page to open. In particular, HTTP 407 is proxy authentication. */
export function diagnosticSettings(code: string): 'proxy' | 'download' {
  return code === 'http407' || code.startsWith('proxy') || code.startsWith('route') || code.startsWith('net') ? 'proxy' : 'download'
}

/** Keep a failed write as the comparison baseline across passive snapshots, which never perform a write. */
export function recheckBaseline(t: TFunction, previous: DownloadDiagnosticFinding | undefined, findings: readonly DownloadDiagnosticFinding[]) {
  const failedWrite = findings.find((item) => item.code === 'directoryFailed' && item.level === 'error')
  if (failedWrite) return failedWrite
  if (previous?.code === 'directoryFailed' && recheckOutcome(previous, findings) === 'webDiagUnverified') return previous
  return findings.find((item) => (item.level === 'error' || item.level === 'warning' ||
    ['queued', 'queuePosition', 'scheduled', 'paused'].includes(item.code)) && knownFinding(t, item.code))
}

/** The absence of a previous finding alone is not evidence of recovery. */
export function recheckOutcome(previous: DownloadDiagnosticFinding, findings: readonly DownloadDiagnosticFinding[]): string {
  if (previous.code === 'httpStatus') {
    const status = previous.value
    return status !== undefined && Number.isInteger(status) && status >= 400 && status < 600
      && findings.some((item) => item.code === previous.code && item.value === status && ['error', 'warning', 'info'].includes(item.level))
      ? 'webDiagPersists' : 'webDiagUnverified'
  }
  if (findings.some((item) => item.code === previous.code && ['error', 'warning', 'info'].includes(item.level))) return 'webDiagPersists'
  const positive = findings.some((item) => {
    if (item.level !== 'ok' && item.level !== 'info') return false
    switch (previous.code) {
      case 'directoryFailed': return item.code === 'directoryOk' && item.level === 'ok'
      case 'hostOffline': return item.code === 'hostConnected'
      case 'queued': case 'queuePosition': case 'queueStopped': case 'scheduled': case 'selectionPending': case 'paused':
        return item.code === 'downloading' || item.code === 'completed' || item.code === 'seeding'
      case 'failed': case 'ioFailure': case 'checksumMismatch': case 'rangeFailure':
        return item.code === 'completed'
      default: return item.code === previous.code && item.level === 'ok'
    }
  })
  return positive ? 'webDiagResolved' : 'webDiagUnverified'
}

export function recheckMessage(t: TFunction, outcome: string, previous: DownloadDiagnosticFinding): string {
  // The report shows the current HTTP status. Don't label it with an unverified old number.
  if (previous.code === 'httpStatus' && outcome === 'webDiagUnverified') return t(outcome)
  return `${t(outcome)} · ${t(`downloadDiag_${previous.code}`, { value: previous.value ?? '—' })}`
}
