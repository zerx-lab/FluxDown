import { CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS, RSS_ITEM_STATUS, TASK_STATUS } from '../../lib/rpc/protocol'
import type { RssItemDto, RssSourceDto, ServiceHello } from '../../lib/rpc/protocol'
import type { RpcState } from '../../lib/rpc/store'
import { tablesLoading, taskById } from '../../lib/rpc/apply'

export type FetchOutcome = Pick<RssSourceDto, 'failCount' | 'lastSuccessAt'>

/** Starting an attempt changes lastFetchAt, not its outcome. Only a published outcome supersedes the receipt. */
export function awaitingRefresh(requested: FetchOutcome, current: FetchOutcome) {
  return requested.failCount === current.failCount && requested.lastSuccessAt === current.lastSuccessAt
}

/** The GUID may itself be a private URL. This target lives only in the mounted item pane. */
export interface DiagnosisTarget {
  instanceId: string
  sourceId: string
  revision: number
  guid: string
  taskId: string
  createdAt: string
}

export function canDisableSource(
  { snapshot, connection, hello }: RpcState,
  instanceId: string | undefined,
  { sourceId, updatedAt }: Pick<RssSourceDto, 'sourceId' | 'updatedAt'>,
): boolean {
  return connection.phase === 'ready' && !!snapshot?.daemonConnected && hello?.instanceId === instanceId &&
    snapshot.daemon.rssSources.some((source) =>
      source.sourceId === sourceId && source.updatedAt === updatedAt && source.enabled)
}

export function canDiagnose(hello: ServiceHello | null) {
  return !!hello?.instanceId && hello.capabilities?.includes(CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS)
}

export function failedTaskCreatedAt(state: RpcState, target: Omit<DiagnosisTarget, 'createdAt'>) {
  const { hello, snapshot, connection } = state
  if (!canDiagnose(hello) || hello?.instanceId !== target.instanceId || connection.phase !== 'ready' || !snapshot?.daemonConnected) return
  const { daemon } = snapshot
  if (tablesLoading(daemon) || (daemon.rssItemRevisions[target.sourceId] ?? 0) !== target.revision ||
    !daemon.rssSources.some((source) => source.sourceId === target.sourceId)) return
  const task = taskById(daemon.tasks, target.taskId)
  return task?.status === TASK_STATUS.error ? task.createdAt : undefined
}

export function matchesDiagnosis(target: DiagnosisTarget, sourceId: string, item?: RssItemDto) {
  return target.sourceId === sourceId && item?.sourceId === sourceId && item.guid === target.guid &&
    item.status === RSS_ITEM_STATUS.downloaded && !!item.taskId && item.taskId === target.taskId
}
