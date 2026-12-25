// 「文件已存在」待选的 React 绑定，以及「稍后决定」的本地隐藏状态
// （关闭对话框不发 RPC，请求照常等待超时）。

import { useMemo, useSyncExternalStore } from 'react'
import { useDaemon } from '../../../lib/rpc'
import type { SelectionRequestDto } from '../../../lib/rpc'
import { collectFileConflicts, conflictTaskIds } from './fileConflict'
import type { FileConflict } from './fileConflict'

let dismissed: ReadonlySet<string> = new Set()
const listeners = new Set<() => void>()

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

function publish(next: ReadonlySet<string>): void {
  dismissed = next
  for (const listener of listeners) listener()
}

/** 「稍后决定」：隐藏当前全部请求；顺带丢弃已不存在的旧 id。 */
export function dismissFileConflicts(conflicts: readonly FileConflict[]): void {
  publish(new Set(conflicts.map((conflict) => conflict.requestId)))
}

/** 点任务行角标：重新打开对话框。 */
export function reopenFileConflicts(): void {
  if (dismissed.size > 0) publish(new Set())
}

export function useDismissedFileConflicts(): ReadonlySet<string> {
  return useSyncExternalStore(subscribe, () => dismissed)
}

const EMPTY_SELECTIONS: readonly SelectionRequestDto[] = []

/** 所有待确认的 `fileExists` 请求（`pendingSelections` 变化时才重算）。 */
export function useFileConflicts(): readonly FileConflict[] {
  const selections = useDaemon((daemon) => daemon.pendingSelections, EMPTY_SELECTIONS)
  return useMemo(() => collectFileConflicts(selections), [selections])
}

/** 任务列表用：有待确认冲突的任务 id 集合。 */
export function useConflictTaskIds(): ReadonlySet<string> {
  const conflicts = useFileConflicts()
  return useMemo(() => conflictTaskIds(conflicts), [conflicts])
}
