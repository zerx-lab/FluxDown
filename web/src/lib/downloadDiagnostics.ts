import type { TFunction } from '../i18n'
import type { DownloadDiagnosticFinding, DownloadDiagnosticReport, GameModeStatusDto, RpcState, ServiceEvent, TaskDto } from './rpc'
import { tablesLoading, taskById } from './rpc/apply'

function gameDownloadLimit(mode?: GameModeStatusDto): number {
  return mode?.active ? mode.effectiveDownloadLimitBytes ?? 0 : 0
}

/** Only the authenticated agent's daemon owns these ids. Remote task projections are not eligible. */
export function diagnosticContext(state: RpcState, taskId?: string) {
  const { snapshot, hello, connection } = state
  if (connection.phase !== 'ready' || !snapshot || !hello) return null
  const { daemon } = snapshot
  const task = taskId ? taskById(daemon.tasks, taskId) : undefined
  const fragments = taskId ? daemon.taskRuntime[taskId]?.hlsFragments : undefined
  // Do not invalidate on ordinary speed or byte samples. Include all scope transitions
  // visible in the projection; the agent also checks its authoritative generation.
  return {
    hello, session: snapshot.session, connected: snapshot.daemonConnected,
    loading: tablesLoading(daemon), config: daemon.config.revision, queues: daemon.queues,
    positions: daemon.queuePositions, gameLimit: gameDownloadLimit(snapshot.gameMode),
    taskId, createdAt: task?.createdAt, status: task?.status, seeding: task?.seedingStatus,
    fileName: task?.fileName, fileMissing: task?.fileMissing, queueId: task?.queueId,
    route: task?.autoRoute, proxy: task?.proxyUrl, destination: taskId ? task?.saveDir : daemon.runtimeStats.saveDir, url: task?.url,
    method: task?.requestMethod, auth: task?.properties?.authRef, scheduled: task?.properties?.scheduledAt,
    limit: task?.properties?.downloadLimitBps, btLimit: task?.btDownloadLimitBps,
    error: task?.errorMessage, failure: task?.offlineFailureRevision,
    merging: !!fragments && fragments.total > 0 && fragments.written === fragments.total,
    selection: taskId ? daemon.pendingSelections.find((request) => request.taskId === taskId) : undefined,
  }
}

interface ReviewScope {
  taskId: string | undefined
  status: number | undefined
  destination: string | undefined
  gameLimit: number
}

/** Compare every frame with the original review, not the final projection of a coalesced batch. */
export function invalidatesReview(frame: ServiceEvent, context: ReviewScope): boolean {
  const { taskId, status, destination, gameLimit } = context
  if (frame.service === 'agent' && frame.event.type !== 'daemon') {
    if (frame.event.type === 'gameModeChanged') return gameDownloadLimit(frame.event.data) !== gameLimit
    return frame.event.type === 'sessionRevoked' || frame.event.type === 'sessionChanged'
      || frame.event.type === 'daemonSnapshotReplaced' || frame.event.type === 'daemonConnectionChanged'
  }
  const event = frame.service === 'daemon' ? frame.event : frame.event.type === 'daemon' ? frame.event.data : undefined
  switch (event?.type) {
    case 'snapshotReplaced': case 'tablesReloading': case 'configChanged': case 'queuesChanged': return true
    case 'runtimeStatsChanged': return !taskId && event.data.saveDir !== destination
    case 'selectionPending': case 'taskChanged': case 'taskDeleted': return event.data.taskId === taskId
    case 'selectionResolved': return taskId !== undefined
    case 'tasksChanged': return !!taskId && event.data.some((task) => task.taskId === taskId)
    case 'tasksDeleted': return !!taskId && event.data.taskIds.includes(taskId)
    case 'engine': return event.data.type === 'tasksSnapshot'
      || (event.data.type === 'taskRouteChanged' && event.data.taskId === taskId)
      || (event.data.type === 'taskProgress' && event.data.taskId === taskId
        && (event.data.status !== status || (event.data.saveDir !== '' && event.data.saveDir !== destination)))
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
