// 应用内更新的 React 绑定与「忽略此版本」的浏览器存取；状态唯一来源是 agent，纯判定见 updateView.ts。

import { useSyncExternalStore } from 'react'
import { useRpcSelector } from './rpc'
import type { RpcState, UpdateStatusDto } from './rpc'
import { versionBadge } from './updateView'
import type { VersionBadge } from './updateView'

const selectUpdate = (state: RpcState): UpdateStatusDto | null => state.snapshot?.update ?? null

/** 当前更新状态；快照未就绪时为 null。 */
export function useUpdateStatus(): UpdateStatusDto | null {
  return useRpcSelector(selectUpdate)
}

/** 记录「已忽略的版本」的 localStorage 键（按版本忽略，新版本发布后重新提示；移动端横幅与桌面版本条目共用）。 */
export const UPDATE_BANNER_DISMISS_KEY = 'fluxdown.updateBannerDismissed'

function readIgnoredVersion(): string | null {
  try {
    return localStorage.getItem(UPDATE_BANNER_DISMISS_KEY)
  } catch {
    return null
  }
}

let ignoredVersion: string | null = readIgnoredVersion()
const ignoredListeners = new Set<() => void>()

function subscribeIgnored(listener: () => void): () => void {
  ignoredListeners.add(listener)
  return () => {
    ignoredListeners.delete(listener)
  }
}

/** 已忽略的版本（横幅 ×、版本条目「忽略此版本」共用，各处同步刷新）。 */
export function useIgnoredVersion(): string | null {
  return useSyncExternalStore(subscribeIgnored, () => ignoredVersion)
}

export function ignoreVersion(version: string): void {
  ignoredVersion = version
  try {
    localStorage.setItem(UPDATE_BANNER_DISMISS_KEY, version)
  } catch {
    // 存储不可用（隐私模式等）：本次会话内仍按内存状态忽略。
  }
  for (const listener of ignoredListeners) listener()
}

/** 当前版本条目形态（快照未就绪时 null）。 */
export function useVersionBadge(): VersionBadge | null {
  const status = useUpdateStatus()
  const ignored = useIgnoredVersion()
  return status ? versionBadge(status, ignored) : null
}
