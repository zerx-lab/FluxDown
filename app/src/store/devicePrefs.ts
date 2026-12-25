// 本设备偏好（CONTRACT §3.4）：启动参数给全量，之后以外壳 `prefs.changed` 的全量为准。
import { batch } from "nsh";
import type { Bridge, PrefValue, PrefValues } from "../bridge";
import { bridge } from "../bridge";
import { KeyedSignal } from "./keyedSignal";
import { logFailure } from "./log";
import { reportSaveFailure } from "./saveFailure";

export type PrefChanges = Readonly<Record<string, PrefValue | null>>;

export interface DevicePrefs {
  /** 没有存过或类型不符时为 `fallback`。 */
  get(key: string, fallback: string): string;
  get(key: string, fallback: number): number;
  get(key: string, fallback: boolean): boolean;
  /** 只接受 `options` 里的取值，其余为 `fallback`。 */
  choice<T extends string>(key: string, options: readonly T[], fallback: T): T;
  /** 立即生效并交给外壳落盘；`null` 删除。落盘失败时恢复原值并记入 `saveFailure`，不拒绝。 */
  set(key: string, value: PrefValue | null): Promise<void>;
  /** 几个键一起生效、一起落盘。 */
  setAll(changes: PrefChanges): Promise<void>;
  /** 同 `set`，但由调用处就地说明失败：落盘失败返回 `false`，不记入 `saveFailure`。 */
  save(key: string, value: PrefValue | null): Promise<boolean>;
}

/** 已生效、外壳还没有全部回答的改动。期间推来的可能是上一次写入的值，不采用。 */
interface Unsaved {
  value: PrefValue | null;
  writes: number;
}

export function createDevicePrefs(source: Bridge): DevicePrefs {
  let saved: PrefValues = source.launch.prefs;
  const unsaved = new Map<string, Unsaved>();
  const values = new KeyedSignal<string, PrefValue | null>((key) => {
    const change = unsaved.get(key);
    return change === undefined ? (saved[key] ?? null) : change.value;
  });

  source.on("prefs.changed", (event) => {
    saved = event.values;
    batch(() => values.refresh(null));
  });

  function get(key: string, fallback: string): string;
  function get(key: string, fallback: number): number;
  function get(key: string, fallback: boolean): boolean;
  function get(key: string, fallback: PrefValue): PrefValue {
    const value = values.read(key);
    return value !== null && typeof value === typeof fallback ? value : fallback;
  }

  /** 失败时恢复原值后拒绝。 */
  async function write(changes: PrefChanges): Promise<void> {
    const keys = Object.keys(changes);
    for (const key of keys) {
      unsaved.set(key, { value: changes[key], writes: (unsaved.get(key)?.writes ?? 0) + 1 });
    }
    batch(() => values.refresh(keys));
    try {
      await source.native.prefs.set({ values: { ...changes } });
      saved = { ...saved };
      for (const key of keys) {
        const value = changes[key];
        if (value === null) delete saved[key];
        else saved[key] = value;
      }
    } finally {
      for (const key of keys) {
        const change = unsaved.get(key);
        if (change === undefined) continue;
        change.writes -= 1;
        if (change.writes === 0) unsaved.delete(key);
      }
      batch(() => values.refresh(keys));
    }
  }

  const setAll = (changes: PrefChanges): Promise<void> => write(changes).catch(reportSaveFailure);

  return {
    get,
    choice(key, options, fallback) {
      const value = values.read(key);
      return options.find((option) => option === value) ?? fallback;
    },
    set: (key, value) => setAll({ [key]: value }),
    setAll,
    async save(key, value) {
      try {
        await write({ [key]: value });
        return true;
      } catch (error) {
        logFailure(source, "prefs.set", error);
        return false;
      }
    },
  };
}

export const prefs: DevicePrefs = createDevicePrefs(bridge);
