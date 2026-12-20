import { RpcError } from '../../../../lib/rpc/error'
import { METHOD_NOT_FOUND_CODE } from '../../../../lib/rpc/protocol/error'
import type { DropFolderRejection, DropFolderResult, DropFolderStatus } from '../../../../lib/rpc/protocol/dropFolder'
import type { TFunction } from '../../../../i18n'
import type { ConnectionPhase } from '../../../../lib/rpc/store'

export function dropFolderConnection({ connection, snapshot }: {
  connection: { phase: ConnectionPhase }
  snapshot: { daemonConnected: boolean } | null
}) {
  if (connection.phase !== 'ready' || !snapshot) return 'hidden'
  return snapshot.daemonConnected ? 'ready' : 'offline'
}

export function dropFolderError(error: unknown): string {
  if (error instanceof RpcError) {
    if (error.code === METHOD_NOT_FOUND_CODE || error.is('unsupported')) return 'dropFolderCode_unsupported'
    if (error.is('unauthorized')) return 'dropFolderUnauthorized'
    if (error.is('timeout')) return 'dropFolderTimeout'
    if (error.is('unavailable')) return 'dropFolderOffline'
    if (error.is('conflict')) return 'dropFolderCode_conflict'
    if (error.is('invalidArgument')) return 'dropFolderCode_invalid'
  }
  return 'dropFolderCode_failed'
}

export function btControls({ enabled, btEnabled, rulesEnabled, issue }: Pick<DropFolderStatus, 'enabled' | 'btEnabled' | 'rulesEnabled' | 'issue'>, globalBt: boolean) {
  const blocked = issue === 'permission' || issue === 'identity' || issue === 'invalid' || issue === 'failed'
  const allowed = enabled && rulesEnabled && globalBt && !blocked
  return {
    canToggleMaster: enabled || !blocked,
    canToggle: btEnabled || allowed,
    canRetry: btEnabled && allowed,
  }
}

export function sourceLabel(t: TFunction, { file, line }: Pick<DropFolderRejection, 'file' | 'line'>): string {
  if (!file) return ''
  return line && line > 0 ? t('dropFolderLine', { file, line }) : t('dropFolderFile', { file })
}

export function splitResults(results: readonly DropFolderResult[]) {
  const attention: DropFolderResult[] = []
  const routine: DropFolderResult[] = []
  for (const result of results) {
    const group = result.code === 'created' || result.code === 'duplicate' ? routine : attention
    group.push(result)
    if (routine.length + attention.length === 50) break
  }
  return { attention, routine }
}

export type DropFolderAction =
  | { kind: 'refresh' | 'first' }
  | { kind: 'next'; before: number }
  | { kind: 'master' | 'bt'; enabled: boolean; generation: number }
  | { kind: 'rescan' }
  | { kind: 'retry'; taskId: string; revision: number; generation: number }

export function actionFeedback(t: TFunction, action: DropFolderAction, error: string) {
  if (action.kind === 'retry') {
    const { taskId } = action
    return error ? t('dropFolderRetryFailed', { taskId, reason: t(error) }) : t('dropFolderRetryAccepted', { taskId })
  }
  if (error) return t(error)
  switch (action.kind) {
    case 'master': return t(action.enabled ? 'dropFolderEnabledDone' : 'dropFolderDisabledDone')
    case 'bt': return t(action.enabled ? 'dropFolderBtEnabledDone' : 'dropFolderBtDisabledDone')
    case 'rescan': return t('dropFolderAccepted')
    default: return ''
  }
}

// An accepted write may already have changed the generation or consumed the rejection.
// Never replay it on a lost receipt; read back the current state and retain the warning.
export async function updateDropFolder<T>(write: () => Promise<T>, read: () => Promise<T>) {
  try {
    return { status: await write(), error: '' }
  } catch (error) {
    if (!(error instanceof RpcError) || !(error.requestDelivery === 'receiptLost' || error.is('timeout') || error.is('conflict'))) throw error
    return { status: await read(), error: dropFolderError(error) }
  }
}
