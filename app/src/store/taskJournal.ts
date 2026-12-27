// 任务日志的推送。日志不在快照里：每批把新记录按任务交给订阅者，自己不保留。
import type { TaskActivityDto } from "../shared/protocol";

/** `null`：收到了整份快照，在它之前推送的记录可能没有送到，要自己补取一次。 */
export type TaskActivityListener = (entries: readonly TaskActivityDto[] | null) => void;

export class TaskJournal {
  private readonly listeners = new Map<string, Set<TaskActivityListener>>();

  /** 返回取消订阅的函数。 */
  on(taskId: string, listener: TaskActivityListener): () => void {
    let listeners = this.listeners.get(taskId);
    if (listeners === undefined) {
      listeners = new Set();
      this.listeners.set(taskId, listeners);
    }
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
      if (listeners.size === 0 && this.listeners.get(taskId) === listeners) this.listeners.delete(taskId);
    };
  }

  /** 没有人看的任务不收集。 */
  wants(taskId: string): boolean {
    return this.listeners.has(taskId);
  }

  /** `resynced`：这一批里有整份快照，`entries` 只含它之后的。 */
  deliver(entries: ReadonlyMap<string, readonly TaskActivityDto[]>, resynced: boolean): void {
    const targets = resynced ? this.listeners.keys() : entries.keys();
    for (const taskId of [...targets]) {
      for (const listener of [...(this.listeners.get(taskId) ?? [])]) {
        if (resynced) listener(null);
        const added = entries.get(taskId);
        if (added !== undefined) listener(added);
      }
    }
  }
}
