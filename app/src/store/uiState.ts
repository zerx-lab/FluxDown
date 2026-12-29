// 没写完的内容与最近搜索，存在本机。
import { untracked } from "nsh";
import type { Bridge } from "../bridge";
import type { JsonValue } from "../shared/protocol";
import type { DevicePrefs } from "./devicePrefs";

const DRAFT_PREFIX = "mobile.draft.";
const SEARCHES_KEY = "mobile.recent_searches";
const MAX_SEARCHES = 10;
const SAVE_DELAY_MS = 500;

export class Drafts {
  private readonly prefs: DevicePrefs;
  private readonly unsaved = new Map<string, JsonValue>();
  private timer: ReturnType<typeof setTimeout> | undefined;

  constructor(source: Bridge, prefs: DevicePrefs) {
    this.prefs = prefs;
    // 退到后台后进程随时可能被回收。
    source.on("lifecycle", ({ visible }) => {
      if (!visible) this.save();
    });
  }

  /** 上次留下的内容，没有时为 `null`。可能是旧版本写的，字段由页面核对。 */
  read(name: string): JsonValue {
    const unsaved = this.unsaved.get(name);
    if (unsaved !== undefined) return unsaved;
    const text = untracked(() => this.prefs.get(DRAFT_PREFIX + name, ""));
    return text === "" ? null : (JSON.parse(text) as JsonValue);
  }

  /** 停止改动半秒后保存；`null` 删除。Cookie、密码不要放进来。 */
  write(name: string, value: JsonValue): void {
    this.unsaved.set(name, value);
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.save(), SAVE_DELAY_MS);
  }

  private save(): void {
    clearTimeout(this.timer);
    if (this.unsaved.size === 0) return;
    const changes: Record<string, string | null> = {};
    for (const [name, value] of this.unsaved) {
      changes[DRAFT_PREFIX + name] = value === null ? null : JSON.stringify(value);
    }
    this.unsaved.clear();
    void this.prefs.setAll(changes);
  }
}

export class RecentSearches {
  private readonly prefs: DevicePrefs;

  constructor(prefs: DevicePrefs) {
    this.prefs = prefs;
  }

  /** 最近的在前。 */
  list(): readonly string[] {
    const text = this.prefs.get(SEARCHES_KEY, "");
    return text === "" ? [] : (JSON.parse(text) as string[]);
  }

  add(query: string): void {
    const text = query.trim();
    if (text !== "") this.save([text, ...this.without(text)].slice(0, MAX_SEARCHES));
  }

  remove(query: string): void {
    this.save(this.without(query));
  }

  clear(): void {
    void this.prefs.set(SEARCHES_KEY, null);
  }

  private without(query: string): string[] {
    return untracked(() => this.list()).filter((item) => item !== query);
  }

  private save(items: readonly string[]): void {
    void this.prefs.set(SEARCHES_KEY, JSON.stringify(items));
  }
}
