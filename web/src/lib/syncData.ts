// 云同步读侧的共享缓存：范围树 / 待处理 / 变更记录各一份，同步页、设置行云标记、插件页、RSS / Webhook 页共用，
// 不为每个消费者各发一次请求。agent 没有单独的「范围已变」事件，任何变化都会让快照里的 `sync`（`SyncChanged`）
// 换新引用，所以以它为刷新信号：同一个 `sync` 引用只读取一次（不轮询）；读取期间保留上一份数据，避免闪烁。

import { useEffect, useSyncExternalStore } from 'react'
import { rpc, useAgent, useConnection } from './rpc'
import type { AgentSnapshot, SyncHistoryEntryDto, SyncPendingDto, SyncScopeDto, SyncStatusDto } from './rpc/protocol'

export interface SyncQueryState<T> {
  data: T | null
  /** 最近一次读取失败（数据保留上一份）。 */
  failed: boolean
}

export interface SyncStore<T> {
  subscribe: (listener: () => void) => () => void
  snapshot: () => SyncQueryState<T>
  /** 按 `sync` 引用去重：同一引用已读过（或正在读）不再发请求；上次失败则重试。 */
  request: (sync: SyncStatusDto) => void
}

export function createSyncStore<T>(fetcher: () => Promise<T>): SyncStore<T> {
  let state: SyncQueryState<T> = { data: null, failed: false }
  let requestedFor: SyncStatusDto | null = null
  let inflight = false
  let generation = 0
  const listeners = new Set<() => void>()
  const publish = (next: SyncQueryState<T>) => {
    state = next
    for (const listener of listeners) listener()
  }
  return {
    subscribe: (listener) => {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    snapshot: () => state,
    request: (sync) => {
      if (requestedFor === sync && (inflight || !state.failed)) return
      requestedFor = sync
      inflight = true
      const mine = ++generation
      fetcher().then(
        (data) => {
          if (mine !== generation) return
          inflight = false
          publish({ data, failed: false })
        },
        () => {
          if (mine !== generation) return
          inflight = false
          publish({ data: state.data, failed: true })
        },
      )
    },
  }
}

export const scopeStore = createSyncStore<SyncScopeDto>(() => rpc.agent.sync.scope())
export const pendingStore = createSyncStore<SyncPendingDto[]>(() => rpc.agent.sync.pending())
export const historyStore = createSyncStore<SyncHistoryEntryDto[]>(() => rpc.agent.sync.history())

const IDLE: SyncQueryState<never> = { data: null, failed: false }

/** 订阅一份共享数据；`enabled` 为假时本消费者不读取、也不显示（返回空状态）。 */
export function useSyncStore<T>(store: SyncStore<T>, sync: SyncStatusDto, enabled: boolean): SyncQueryState<T> {
  const state = useSyncExternalStore(store.subscribe, store.snapshot)
  useEffect(() => {
    if (enabled) store.request(sync)
  }, [store, sync, enabled])
  return enabled ? state : IDLE
}

const NO_SYNC: SyncStatusDto = { enabled: false, revision: 0, dirtyKeys: [], lastError: null }
const selectSync = (snapshot: AgentSnapshot) => snapshot.sync
const selectLoggedIn = (snapshot: AgentSnapshot) => snapshot.session !== null

export interface SyncAccess {
  sync: SyncStatusDto
  /** 已登录且已开启配置同步：同步相关的行内标记 / 草稿 / 提示只在此时出现。 */
  active: boolean
  /** 未连上本机服务：只读。 */
  readOnly: boolean
}

export function useSyncAccess(): SyncAccess {
  const sync = useAgent(selectSync, NO_SYNC)
  const loggedIn = useAgent(selectLoggedIn, false)
  const readOnly = useConnection().phase !== 'ready'
  return { sync, active: loggedIn && sync.enabled, readOnly }
}

export function useSyncScope(): SyncQueryState<SyncScopeDto> {
  const { sync, active } = useSyncAccess()
  return useSyncStore(scopeStore, sync, active)
}

export function useSyncPending(): SyncQueryState<SyncPendingDto[]> {
  const { sync, active } = useSyncAccess()
  return useSyncStore(pendingStore, sync, active)
}
