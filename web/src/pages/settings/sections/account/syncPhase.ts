// 配置同步状态阶段（GPUI `crates/account/src/sync_scope.rs::sync_phase`）：账户页云功能卡片与活动栏账户卡片共用。

export type SyncPhase = 'off' | 'halted' | 'error' | 'connecting' | 'syncing' | 'synced'

/** 状态优先级：未启用 → 暂停(halted) → 失败 → 连接中 → 同步中(有脏键) → 已同步。 */
export function syncPhase(sync: {
  enabled: boolean
  halted?: boolean
  connected?: boolean
  lastError: string | null
  lastErrorReason?: string | null
  dirtyKeys: readonly string[]
}): SyncPhase {
  if (!sync.enabled) return 'off'
  if (sync.halted) return 'halted'
  if (sync.lastError || sync.lastErrorReason) return 'error'
  if (sync.connected === false) return 'connecting'
  return sync.dirtyKeys.length > 0 ? 'syncing' : 'synced'
}
