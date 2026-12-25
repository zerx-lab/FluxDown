// 刚从新建面板建好的任务：传输面板里它们的行高亮一次（DESIGN §5）。
import { signal } from "nsh";

const HIGHLIGHT_MS = 1600;
const NONE: ReadonlySet<string> = new Set();

const recent = signal(NONE);

/** 在行里读取；面板收起后变为 true，高亮结束后回到 false。 */
export const isJustCreated = (taskId: string): boolean => recent().has(taskId);

/** 面板收起之后调用，否则高亮被面板挡住。 */
export function highlightCreated(taskIds: readonly string[]): void {
  if (taskIds.length === 0) return;
  const shown = new Set(taskIds);
  recent.set(shown);
  setTimeout(() => recent.update((current) => (current === shown ? NONE : current)), HIGHLIGHT_MS);
}
