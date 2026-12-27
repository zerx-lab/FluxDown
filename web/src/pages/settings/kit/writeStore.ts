// 设置写回泵：乐观本地覆盖 + 250ms 防抖合并 + daemon 修订冲突自动重试（对应 GPUI `crates/settings/src/store.rs`）。
//
// - daemon 键 → `daemon.config.patch({expectedRevision, values})`；落在云同步目录里的 daemon 键
//   改走 `agent.preferences.patch`（同步键名，JSON 值），与 GPUI `set_daemon` 一致。
// - agent 偏好 → `agent.preferences.patch`；云同步目录内的键默认同步，其余 `sync:false`（设备本地）。
// - 覆盖层只用于让控件立刻回显；写回成功后短暂保留（等快照事件追上）再丢弃，失败立即回滚。
// - 连接未就绪（只读）时拒绝写入并报「本地服务未连接」。

import { useSyncExternalStore } from 'react'
import { daemonConfigField, rpc, rpcStore, RpcError } from '../../../lib/rpc'
import type { JsonValue } from '../../../lib/rpc'
import { RPC_ERROR_KEYS, rpcErrorKind } from '../../../lib/rpcErrorText'
import type { RpcErrorKind } from '../../../lib/rpcErrorText'
import { SYNCED_PREF_KEYS, DAEMON_SYNC_KEYS, normalizeDaemonValue, daemonWireToJson, resolveDaemonOverlay } from '../../../lib/settingsCatalog'

const FLUSH_DEBOUNCE_MS = 250
const MAX_CONFLICT_RETRIES = 3
/** 写回成功后覆盖层保留时长：足够快照事件到达。 */
const OVERLAY_GRACE_MS = 2000

export type SettingsErrorKind = RpcErrorKind

export interface SettingsError {
  kind: SettingsErrorKind
  detail: string
}

/** 对应 assets/i18n 的既有键（同 GPUI `SettingsErrorKind::i18n_key`）。 */
export const SETTINGS_ERROR_KEYS = RPC_ERROR_KEYS

// ── 存储 ──

interface PendingPref {
  value: JsonValue
  synced: boolean
  /** 同步类 daemon 键经偏好通道写回时，对应的 daemon 存储键与规范化 wire 值（用于清理其覆盖层）。 */
  daemonKey?: string
  daemonWire?: string
}

let overlayDaemon = new Map<string, string>()
/** 写入时快照里该 daemon 键的值：快照之后偏离它且不等于覆盖值，说明被外部改动，覆盖层作废。 */
let overlayBaseline = new Map<string, string | undefined>()
let overlayPrefs = new Map<string, JsonValue>()
let pendingDaemon = new Map<string, string>()
let pendingPrefs = new Map<string, PendingPref>()

function dropDaemonOverlay(key: string): boolean {
  overlayBaseline.delete(key)
  return overlayDaemon.delete(key)
}

function rollbackPref(key: string, pending: PendingPref): void {
  overlayPrefs.delete(key)
  if (pending.daemonKey !== undefined) dropDaemonOverlay(pending.daemonKey)
}
let error: SettingsError | null = null
let version = 0
let scheduled: ReturnType<typeof setTimeout> | null = null
let inflight = false
let conflictRetries = 0
/** 冲突时服务端回带的最新修订（快照事件可能稍晚）。 */
let revisionHint = 0
const listeners = new Set<() => void>()

function emit(): void {
  version += 1
  for (const listener of listeners) listener()
}

const subscribe = (listener: () => void): (() => void) => {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function isReady(): boolean {
  return rpcStore.peek().connection.phase === 'ready'
}

function setError(kind: SettingsErrorKind, detail = ''): void {
  error = { kind, detail }
  emit()
}

export function clearSettingsError(): void {
  if (error === null) return
  error = null
  emit()
}

/** 最近一次写回失败；无则 null。 */
export function useSettingsError(): SettingsError | null {
  return useSyncExternalStore(subscribe, () => error, () => error)
}

function kindOf(err: unknown): SettingsErrorKind {
  return err instanceof RpcError ? rpcErrorKind(err) : 'failed'
}

function schedule(immediate: boolean): void {
  if (scheduled !== null) {
    if (!immediate) return
    clearTimeout(scheduled)
  }
  scheduled = setTimeout(
    () => {
      scheduled = null
      void flush()
    },
    immediate ? 0 : FLUSH_DEBOUNCE_MS,
  )
}

function dropOverlayLater(daemon: Map<string, string>, prefs: Map<string, PendingPref>): void {
  setTimeout(() => {
    let changed = false
    for (const [key, value] of daemon) {
      if (overlayDaemon.get(key) === value && !pendingDaemon.has(key)) {
        changed = dropDaemonOverlay(key) || changed
      }
    }
    for (const [key, pending] of prefs) {
      if (pending.daemonKey !== undefined) {
        if (overlayDaemon.get(pending.daemonKey) === pending.daemonWire && !pendingPrefs.has(key)) {
          changed = dropDaemonOverlay(pending.daemonKey) || changed
        }
      } else if (overlayPrefs.get(key) === pending.value && !pendingPrefs.has(key)) {
        overlayPrefs.delete(key)
        changed = true
      }
    }
    if (changed) emit()
  }, OVERLAY_GRACE_MS)
}

/** 立即把待写回的编辑发出去（页面卸载 / 关闭前）。 */
export async function flushSettings(): Promise<void> {
  if (scheduled !== null) {
    clearTimeout(scheduled)
    scheduled = null
  }
  await flush()
}

async function flush(): Promise<void> {
  if (inflight) return
  if (pendingDaemon.size === 0 && pendingPrefs.size === 0) return
  if (!isReady()) {
    // 只读：丢弃编辑并回滚覆盖层。
    for (const key of pendingDaemon.keys()) dropDaemonOverlay(key)
    for (const [key, pending] of pendingPrefs) rollbackPref(key, pending)
    pendingDaemon = new Map()
    pendingPrefs = new Map()
    setError('disconnected')
    return
  }
  inflight = true
  const daemonValues = pendingDaemon
  const prefValues = pendingPrefs
  pendingDaemon = new Map()
  pendingPrefs = new Map()

  const requeueDaemon = () => {
    for (const [key, value] of daemonValues) if (!pendingDaemon.has(key)) pendingDaemon.set(key, value)
  }
  const requeuePrefs = (entries: [string, PendingPref][]) => {
    for (const [key, pending] of entries) if (!pendingPrefs.has(key)) pendingPrefs.set(key, pending)
  }
  const synced = [...prefValues].filter(([, pending]) => pending.synced)
  const local = [...prefValues].filter(([, pending]) => !pending.synced)
  const toValues = (entries: [string, PendingPref][]) => Object.fromEntries(entries.map(([key, pending]) => [key, pending.value]))

  let retry = false
  let failure: unknown = null
  const outcomes: Promise<void>[] = []
  // 只对成功的子调用保留「稍后丢弃覆盖层」；失败的立即回滚，冲突重试的保持原样。
  const okDaemon = new Map<string, string>()
  const okPrefs = new Map<string, PendingPref>()

  if (daemonValues.size > 0) {
    const snapshotRevision = rpcStore.peek().snapshot?.daemon.config.revision ?? 0
    outcomes.push(
      rpc.daemon.config
        .patch({ expectedRevision: Math.max(snapshotRevision, revisionHint), values: Object.fromEntries(daemonValues) })
        .then(() => {
          for (const [key, value] of daemonValues) okDaemon.set(key, value)
        })
        .catch((err: unknown) => {
          if (err instanceof RpcError && err.appCode === 'conflict' && conflictRetries < MAX_CONFLICT_RETRIES) {
            if (err.revision !== undefined) revisionHint = err.revision
            requeueDaemon()
            retry = true
            return
          }
          failure ??= err
          for (const key of daemonValues.keys()) dropDaemonOverlay(key)
        }),
    )
  }
  const prefCall = (entries: [string, PendingPref][], sync: boolean) => {
    if (entries.length === 0) return
    outcomes.push(
      rpc.agent.preferences
        .patch(sync ? { values: toValues(entries) } : { values: toValues(entries), sync: false })
        .then(() => {
          for (const [key, pending] of entries) okPrefs.set(key, pending)
        })
        .catch((err: unknown) => {
          if (err instanceof RpcError && err.appCode === 'conflict' && conflictRetries < MAX_CONFLICT_RETRIES) {
            requeuePrefs(entries)
            retry = true
            return
          }
          failure ??= err
          for (const [key, pending] of entries) rollbackPref(key, pending)
        }),
    )
  }
  prefCall(synced, true)
  prefCall(local, false)

  await Promise.all(outcomes)
  inflight = false
  if (failure !== null) {
    conflictRetries = 0
    const kind = kindOf(failure)
    error = { kind, detail: kind === 'invalidArgument' && failure instanceof Error ? failure.message : '' }
  } else if (retry) {
    conflictRetries += 1
  } else {
    conflictRetries = 0
    if (error !== null && error.kind !== 'invalidArgument') error = null
  }
  dropOverlayLater(okDaemon, okPrefs)
  emit()
  if (pendingDaemon.size > 0 || pendingPrefs.size > 0) schedule(false)
}

if (typeof window !== 'undefined') {
  window.addEventListener('pagehide', () => void flushSettings())
}

// ── 写入 API ──

/** 写一个 daemon 配置键（wire 字符串）。非法值报 invalidArgument（不发请求）。 */
export function setDaemon(key: string, value: string): void {
  if (!isReady()) {
    setError('disconnected')
    return
  }
  const normalized = normalizeDaemonValue(key, value)
  if (normalized instanceof Error) {
    setError('invalidArgument', normalized.message)
    return
  }
  const snapshotValue = rpcStore.peek().snapshot?.daemon.config.values[key]
  const effective = resolveDaemonOverlay(overlayDaemon.get(key), overlayBaseline.get(key), snapshotValue)
  const current = effective ?? snapshotValue ?? daemonConfigField(key)?.default
  if (current === normalized) {
    // 与当前显示值相同：丢弃可能已陈旧的覆盖层，避免它遮住之后的真实值。
    if (overlayDaemon.has(key) && effective === undefined) {
      dropDaemonOverlay(key)
      emit()
    }
    return
  }
  overlayDaemon.set(key, normalized)
  overlayBaseline.set(key, snapshotValue)
  const specKey = DAEMON_SYNC_KEYS[key]
  if (specKey) {
    pendingPrefs.set(specKey, {
      value: daemonWireToJson(specKey, normalized),
      synced: true,
      daemonKey: key,
      daemonWire: normalized,
    })
  } else {
    pendingDaemon.set(key, normalized)
  }
  emit()
  schedule(false)
}

export const setDaemonBool = (key: string, value: boolean): void => setDaemon(key, String(value))
export const setDaemonNumber = (key: string, value: number): void => setDaemon(key, String(value))

/** 写一个 agent 偏好；`immediate` 跳过防抖（外观类需要立即生效）。 */
export function setPref(key: string, value: JsonValue, options?: { immediate?: boolean }): void {
  if (!isReady()) {
    setError('disconnected')
    return
  }
  const current = overlayPrefs.has(key)
    ? overlayPrefs.get(key)
    : (rpcStore.peek().snapshot?.preferences.values as Record<string, JsonValue> | undefined)?.[key]
  if (current === value) return
  overlayPrefs.set(key, value)
  pendingPrefs.set(key, { value, synced: SYNCED_PREF_KEYS.has(key) })
  emit()
  schedule(options?.immediate === true)
}

// ── 读取 hooks（覆盖层 ?? 快照 ?? 默认）──

/** daemon 配置值（wire 字符串）；缺省取目录默认值。 */
export function useDaemonValue(key: string): string {
  const overlay = useSyncExternalStore(subscribe, () => overlayDaemon.get(key), () => undefined)
  const baseline = useSyncExternalStore(subscribe, () => overlayBaseline.get(key), () => undefined)
  const snapshot = useSyncExternalStore(
    rpcStore.subscribe,
    () => rpcStore.getPublished().snapshot?.daemon.config.values[key],
    () => undefined,
  )
  return resolveDaemonOverlay(overlay, baseline, snapshot) ?? snapshot ?? daemonConfigField(key)?.default ?? ''
}

export function useDaemonBool(key: string): boolean {
  const raw = useDaemonValue(key)
  return raw === 'true' || raw === '1'
}

export function useDaemonNumber(key: string): number {
  const raw = useDaemonValue(key)
  const parsed = Number(raw.trim())
  if (raw.trim() !== '' && Number.isFinite(parsed)) return parsed
  const fallback = Number(daemonConfigField(key)?.default ?? '0')
  return Number.isFinite(fallback) ? fallback : 0
}

/** agent 偏好原值（未设置为 undefined）。 */
export function usePrefRaw(key: string): JsonValue | undefined {
  const overlay = useSyncExternalStore(subscribe, () => overlayPrefs.get(key), () => undefined)
  const snapshot = useSyncExternalStore(
    rpcStore.subscribe,
    () => (rpcStore.getPublished().snapshot?.preferences.values as Record<string, JsonValue> | undefined)?.[key],
    () => undefined,
  )
  return overlay !== undefined ? overlay : snapshot
}

export function usePrefBoolean(key: string, fallback: boolean): boolean {
  const value = usePrefRaw(key)
  return typeof value === 'boolean' ? value : fallback
}

export function usePrefString(key: string, fallback: string): string {
  const value = usePrefRaw(key)
  return typeof value === 'string' ? value : fallback
}

export function usePrefNumber(key: string, fallback: number): number {
  const value = usePrefRaw(key)
  return typeof value === 'number' && Number.isFinite(value) ? value : fallback
}

/** 连接是否就绪；未就绪时设置页只读（写入会被拒绝）。 */
export function useSettingsReadOnly(): boolean {
  return useSyncExternalStore(
    rpcStore.subscribe,
    () => rpcStore.getPublished().connection.phase !== 'ready',
    () => true,
  )
}
