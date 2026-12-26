// 重新下载后，哪个新任务接替了原来的任务。只记在内存里，开着原任务详情的页面据此换到新任务。
import { signal } from "nsh";

/** 原任务 id → 新任务 id；`null` = 请求已经发出，还没有答复。 */
const replacements = new Map<string, string | null>();
const version = signal(0);

/**
 * 接替这个任务的新任务，响应式。`null`：正在重新下载，原任务可能先从列表里消失。
 * 没有重新下载过、没有成功，或主机在原任务上重新开始时为 `undefined`。
 */
export function replacementOf(taskId: string): string | null | undefined {
  version();
  return replacements.get(taskId);
}

/** 用户确认之后、发请求之前调用：删除的推送可能先于答复到达。 */
export function expectReplacements(taskIds: readonly string[]): void {
  for (const taskId of taskIds) replacements.set(taskId, null);
  version.update((n) => n + 1);
}

/** 有了答复：`replacement` 是接手的任务，失败时为 `null`。 */
export function settleReplacement(taskId: string, replacement: string | null): void {
  if (replacement === null || replacement === taskId) replacements.delete(taskId);
  else replacements.set(taskId, replacement);
  version.update((n) => n + 1);
}
