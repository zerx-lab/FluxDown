// `localStorage` / `sessionStorage`。网页宿主给的全局 `localStorage` 已按插件分开并落盘
// （`web/src/pages/plugins/nsh/frameStorage.ts`），这里直接读写它；没有宿主存储时（无头测试）只在本次运行内有效。
// 不能经 `nsh` 的 `Storage`：兼容层会用本类替换全局 `localStorage`，而 nsh 的网页运行时写的就是那个全局名。

/** 浏览器 `Storage` 中用到的部分；nsh 的类型环境没有 DOM。 */
export interface HostStorage {
  readonly length: number;
  key(index: number): string | null;
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

/** 与同一插件的 NSH 界面所存的键分开。 */
const PREFIX = "gpui:";

export class Storage {
  private readonly entries = new Map<string, string>();

  constructor(private readonly backing: HostStorage | null) {
    if (backing === null) return;
    for (let i = 0; i < backing.length; i += 1) {
      const key = backing.key(i);
      if (key?.startsWith(PREFIX)) this.entries.set(key.slice(PREFIX.length), backing.getItem(key) ?? "");
    }
  }

  get length(): number {
    return this.entries.size;
  }
  key(index: number): string | null {
    return [...this.entries.keys()][index] ?? null;
  }
  getItem(key: string): string | null {
    return this.entries.get(String(key)) ?? null;
  }
  setItem(key: string, value: string): void {
    const name = String(key);
    const text = String(value);
    // 超过限额时宿主抛错，内容不变。
    this.backing?.setItem(PREFIX + name, text);
    this.entries.set(name, text);
  }
  removeItem(key: string): void {
    const name = String(key);
    if (this.entries.delete(name)) this.backing?.removeItem(PREFIX + name);
  }
  clear(): void {
    for (const key of [...this.entries.keys()]) this.removeItem(key);
  }
  async flush(): Promise<void> {}
}
