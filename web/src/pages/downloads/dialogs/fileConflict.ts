// 「文件已存在」待选的聚合模型：把 `pendingSelections` 里所有 `fileExists` 请求归为一组。

import type { FileExistsAction, SelectionKind, SelectionRequestDto } from '../../../lib/rpc/protocol'

export type FileExistsKind = Extract<SelectionKind, { type: 'fileExists' }>

export interface FileConflict {
  requestId: string
  taskId: string
  kind: FileExistsKind
  deadlineUnixMs: number
}

/** 提取 `fileExists` 请求，保持快照顺序。 */
export function collectFileConflicts(selections: readonly SelectionRequestDto[]): FileConflict[] {
  const out: FileConflict[] = []
  for (const request of selections) {
    if (request.kind.type === 'fileExists') {
      out.push({ requestId: request.requestId, taskId: request.taskId, kind: request.kind, deadlineUnixMs: request.deadlineUnixMs })
    }
  }
  return out
}

/** 有待确认冲突的任务 id。 */
export function conflictTaskIds(conflicts: readonly FileConflict[]): ReadonlySet<string> {
  return new Set(conflicts.map((conflict) => conflict.taskId))
}

/** 批量按钮可用的动作：重命名 / 覆盖恒可用，跳过仅当每一项都允许。 */
export function bulkActions(conflicts: readonly FileConflict[]): FileExistsAction[] {
  const actions: FileExistsAction[] = ['rename', 'overwrite']
  if (conflicts.length > 0 && conflicts.every((conflict) => conflict.kind.actions.includes('skip'))) actions.push('skip')
  return actions
}

/** 最早的超时时刻（服务端到点按默认「重命名」）；无请求为 null。 */
export function earliestDeadline(conflicts: readonly FileConflict[]): number | null {
  let min: number | null = null
  for (const conflict of conflicts) {
    if (min === null || conflict.deadlineUnixMs < min) min = conflict.deadlineUnixMs
  }
  return min
}

/** 对话框是否应显示：存在尚未被「稍后决定」隐藏的请求（新请求 id 出现即重新弹出）。 */
export function hasUndismissed(conflicts: readonly FileConflict[], dismissed: ReadonlySet<string>): boolean {
  return conflicts.some((conflict) => !dismissed.has(conflict.requestId))
}
