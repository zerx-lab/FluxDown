// 传输面板的名单：正在传输的任务，加上刚完成、还没落进历史的。
import { signal } from "nsh";

/** 完成后在面板里至少停留这么久：流线走满 200 ms，再停 400 ms（DESIGN §4.1）。 */
export const LANDING_MS = 600;

const NONE: readonly string[] = [];

export interface LandingClock {
  now: number;
  /** 此刻可以改变历史的顺序。 */
  open: boolean;
  /** 不再停留，已完成的立即离开。 */
  settle: boolean;
}

export class Landing {
  /** 刚完成的留在原位，次序稳定。 */
  readonly ids = signal<readonly string[]>(NONE);
  private members: readonly string[] = NONE;
  /** 等着离开的任务 -> 看到它完成的时刻。 */
  private readonly finished = new Map<string, number>();

  /** 此刻的名单，不建立依赖。 */
  get current(): readonly string[] {
    return this.members;
  }

  /** 更新名单，返回进入或离开的任务。没有完成就停下的（暂停、失败、删除）立即离开。 */
  update(running: readonly string[], isCompleted: (id: string) => boolean, clock: LandingClock): readonly string[] {
    const entering = new Set(running);
    const kept: string[] = [];
    const left: string[] = [];
    for (const id of this.members) {
      const since = this.finished.get(id) ?? clock.now;
      this.finished.delete(id);
      if (entering.delete(id)) {
        kept.push(id);
      } else if (!clock.settle && isCompleted(id) && !(clock.open && clock.now - since >= LANDING_MS)) {
        kept.push(id);
        this.finished.set(id, since);
      } else {
        left.push(id);
      }
    }
    if (left.length === 0 && entering.size === 0) return NONE;
    this.members = [...kept, ...entering];
    this.ids.set(this.members);
    return [...left, ...entering];
  }

  /** 最早可以离开的时刻；没有等着离开的为 `null`。 */
  dueAt(): number | null {
    return this.finished.size === 0 ? null : Math.min(...this.finished.values()) + LANDING_MS;
  }

  clear(): void {
    this.finished.clear();
    this.members = NONE;
    this.ids.set(NONE);
  }
}
