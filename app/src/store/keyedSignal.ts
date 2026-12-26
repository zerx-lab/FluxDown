// 按键取值的细粒度信号：读某个键的地方只在这个键的值变化时更新。
import type { Signal } from "nsh";
import { batch, signal } from "nsh";

interface Entry<V> {
  value: V;
  /** 只用来通知；值变化一次加一。 */
  version: Signal<number>;
}

/** 键数超过它才清理；同屏的行远少于此。 */
const MIN_LIMIT = 1024;

export class KeyedSignal<K, V> {
  private entries = new Map<K, Entry<V>>();
  private limit = MIN_LIMIT;
  private purged = false;
  private readonly current: (key: K) => V;
  private readonly same: (left: V, right: V) => boolean;

  /** `current` 给出某个键此刻的值；源数据变化后由持有者调用 `refresh`。 */
  constructor(current: (key: K) => V, same: (left: V, right: V) => boolean = Object.is) {
    this.current = current;
    this.same = same;
  }

  read(key: K): V {
    let entry = this.entries.get(key);
    if (entry === undefined) {
      entry = { value: this.current(key), version: signal(0) };
      this.entries.set(key, entry);
    }
    entry.version();
    return entry.value;
  }

  /** 重新取值；`null` = 全部读过的键。没读过的键没有信号，不花时间。 */
  refresh(keys: Iterable<K> | null): void {
    batch(() => {
      this.dropUnread();
      if (keys === null) {
        for (const [key, entry] of this.entries) this.update(key, entry);
        return;
      }
      for (const key of keys) {
        const entry = this.entries.get(key);
        if (entry !== undefined) this.update(key, entry);
      }
    });
  }

  private update(key: K, entry: Entry<V>): void {
    const next = this.current(key);
    if (this.same(entry.value, next)) return;
    entry.value = next;
    entry.version.update((version) => version + 1);
  }

  /**
   * 长列表滚过的行会留下没人再读的键。攒多了就换一张空表并通知全部旧键：
   * 还在屏上的地方重新读一次、登记到新表，其余随旧表释放。
   */
  private dropUnread(): void {
    if (this.purged) {
      this.limit = Math.max(MIN_LIMIT, this.entries.size * 2);
      this.purged = false;
    }
    if (this.entries.size <= this.limit) return;
    const old = this.entries;
    this.entries = new Map();
    this.purged = true;
    for (const entry of old.values()) entry.version.update((version) => version + 1);
  }
}
