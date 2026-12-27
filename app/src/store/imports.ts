// 一台主机上的批量导入：进度与结果。同一主机的几条会话收到同样的推送，共用一份。
import { batch, signal } from "nsh";
import type { ImportUpdate } from "../bridge";
import { KeyedSignal } from "./keyedSignal";

export class HostImports {
  /** 还没确认的编号，按到达先后；只在增减时更新。 */
  readonly ids = signal<readonly string[]>([]);

  private readonly updates = new Map<string, ImportUpdate>();
  /** 确认之后，另一条会话里排着队的推送可能才到。 */
  private readonly acknowledged = new Set<string>();
  private readonly entries = new KeyedSignal<string, ImportUpdate | undefined>((id) => this.updates.get(id));
  private sessions = 0;

  read(importId: string): ImportUpdate | undefined {
    return this.entries.read(importId);
  }

  receive(importId: string, update: ImportUpdate): void {
    if (this.acknowledged.has(importId) || isOutdated(this.updates.get(importId), update)) return;
    this.updates.set(importId, update);
    this.publish([importId]);
  }

  /** 结果已处理，不再列出。还没有结果时不起作用，返回 false。 */
  acknowledge(importId: string): boolean {
    if (this.updates.get(importId)?.kind !== "finished") return false;
    this.acknowledged.add(importId);
    this.updates.delete(importId);
    this.publish([importId]);
    return true;
  }

  attach(): void {
    this.sessions += 1;
  }

  /** 最后一条会话关闭后，没有结果的导入不会再有消息；结果留到确认为止。 */
  detach(): void {
    this.sessions -= 1;
    if (this.sessions > 0) return;
    const abandoned = [...this.updates].flatMap(([id, update]) => (update.kind === "progress" ? [id] : []));
    for (const id of abandoned) this.updates.delete(id);
    if (abandoned.length > 0) this.publish(abandoned);
  }

  private publish(changed: readonly string[]): void {
    batch(() => {
      this.entries.refresh(changed);
      this.ids.update((ids) => (ids.length === this.updates.size ? ids : [...this.updates.keys()]));
    });
  }
}

/** 几条会话的推送快慢不同：结果是终点，进度不倒退。 */
function isOutdated(known: ImportUpdate | undefined, update: ImportUpdate): boolean {
  if (known === undefined || update.kind === "finished") return false;
  return known.kind === "finished" || update.progress.done < known.progress.done;
}
