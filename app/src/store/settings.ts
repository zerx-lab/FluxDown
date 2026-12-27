// 一台主机的设置：daemon 配置与 agent 偏好用同一组读写入口。
// 写入先在界面生效，停止改动 250 ms 后合并发出；修订冲突取新值重放，仍失败则恢复原值并记下原因。
import { batch } from "nsh";
import { BridgeError } from "../bridge";
import { toRpcError } from "../bridge/error";
import type { AgentSnapshot, JsonValue } from "../shared/protocol";
import { RpcError } from "../shared/reducer";
import type { ConfigListDeps } from "../shared/settings";
import { KeyedSignal } from "./keyedSignal";
import type { SessionRpc } from "./rpc";
import { sameData } from "./sameData";
import {
  decodeDaemonValue,
  isDaemonKey,
  normalizeSetting,
  planWrite,
  preferenceDefault,
  splitDirect,
} from "./settingsCatalog";

const DEBOUNCE_MS = 250;
const MAX_REPLAYS = 3;
/** 主机接受后、快照推到之前，界面继续显示新值的最长时间。 */
const CONFIRM_MS = 2000;

export interface SettingsSource {
  rpc: SessionRpc;
  /** 此刻的快照，不建立依赖。 */
  snapshot(): AgentSnapshot | null;
  readonly(): boolean;
}

/** 已在界面生效、快照还没有反映的值。 */
interface Edit {
  value: JsonValue;
  /** 主机已接受，只等快照。 */
  accepted: boolean;
  settled: Promise<boolean>;
  settle(saved: boolean): void;
}

function createEdit(value: JsonValue): Edit {
  let settle: (saved: boolean) => void = () => {};
  const settled = new Promise<boolean>((resolve) => {
    settle = resolve;
  });
  return { value, accepted: false, settled, settle };
}

/** 没有发给主机就能断定的失败；与主机的拒绝同一种错误，界面用同一套说明。 */
const refused = (code: string, message: string, data?: unknown): RpcError =>
  toRpcError(new BridgeError(code, message, data), "settings.set");

const isConflict = (error: unknown): error is RpcError => error instanceof RpcError && error.is("conflict");

export class Settings {
  private readonly source: SettingsSource;
  private readonly edits = new Map<string, Edit>();
  private readonly queued = new Map<string, Edit>();
  private readonly failures = new Map<string, Error>();
  private readonly writers = new Map<unknown, unknown>();
  private readonly values: KeyedSignal<string, JsonValue>;
  private readonly errors: KeyedSignal<string, Error | null>;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private sending: Promise<void> | null = null;
  private config: unknown;
  private preferences: unknown;

  constructor(source: SettingsSource) {
    this.source = source;
    this.values = new KeyedSignal((key) => this.edits.get(key)?.value ?? this.stored(key));
    this.errors = new KeyedSignal((key) => this.failures.get(key) ?? null);
  }

  /** daemon 键按类型给出布尔、数字或文本；偏好为原样 JSON。没有存过时是默认值，没有默认值是 `null`。 */
  value(key: string): JsonValue {
    return this.values.read(key);
  }

  flag(key: string): boolean {
    return this.value(key) === true;
  }

  number(key: string): number {
    const value = this.value(key);
    return typeof value === "number" ? value : 0;
  }

  text(key: string): string {
    const value = this.value(key);
    return typeof value === "string" ? value : "";
  }

  /** 这个键最近一次没有保存成功的原因；再次修改或 `clearErrors` 后消失。 */
  error(key: string): Error | null {
    return this.errors.read(key);
  }

  clearErrors(): void {
    const keys = [...this.failures.keys()];
    this.failures.clear();
    batch(() => this.errors.refresh(keys));
  }

  /** 改一个键。返回是否最终保存成功；失败原因见 `error(key)`，不拒绝。 */
  set(key: string, value: JsonValue): Promise<boolean> {
    if (this.source.readonly()) {
      this.fail([key], refused("unavailable", "host is not connected", { retryable: true, dispatchNotDelivered: true }));
      return Promise.resolve(false);
    }
    const next = normalizeSetting(key, value);
    if (next instanceof Error) {
      this.fail([key], refused("invalidArgument", next.message));
      return Promise.resolve(false);
    }
    this.failures.delete(key);
    const edit = createEdit(next);
    // 还没发出的旧值不再发送，结果随新值而定。
    const replaced = this.queued.get(key);
    if (replaced !== undefined) void edit.settled.then(replaced.settle);
    this.edits.set(key, edit);
    this.queued.set(key, edit);
    this.refresh([key]);
    this.schedule();
    return edit.settled;
  }

  /** 立即发出还在等待的改动，并等到全部有结果。 */
  async flush(): Promise<void> {
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    while (this.sending !== null || this.queued.size > 0) {
      if (this.sending === null) this.send();
      await this.sending;
    }
  }

  /**
   * 列表类配置的写入器（代理规则、Webhook 等）。写入器自己串行化读改写，
   * 因此同一个工厂在一台主机上只创建一次。
   */
  writer<T>(factory: (deps: ConfigListDeps) => T): T {
    let writer = this.writers.get(factory) as T | undefined;
    if (writer === undefined) {
      writer = factory(this.listDeps());
      this.writers.set(factory, writer);
    }
    return writer;
  }

  /** 快照变化后调用。 */
  sync(): void {
    const snapshot = this.source.snapshot();
    const config = snapshot?.daemon.config;
    const preferences = snapshot?.preferences;
    if (config === this.config && preferences === this.preferences) return;
    this.config = config;
    this.preferences = preferences;
    for (const [key, edit] of this.edits) {
      if (edit.accepted && sameData(edit.value, this.stored(key))) this.edits.delete(key);
    }
    this.refresh(null);
  }

  private stored(key: string): JsonValue {
    const snapshot = this.source.snapshot();
    if (isDaemonKey(key)) return decodeDaemonValue(key, snapshot?.daemon.config.values[key]);
    return snapshot?.preferences.values[key] ?? preferenceDefault(key);
  }

  private refresh(keys: Iterable<string> | null): void {
    batch(() => {
      this.values.refresh(keys);
      this.errors.refresh(keys);
    });
  }

  private fail(keys: readonly string[], error: Error): void {
    for (const key of keys) this.failures.set(key, error);
    this.refresh(keys);
  }

  private schedule(): void {
    if (this.timer !== null) clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      this.timer = null;
      if (this.sending === null) this.send();
    }, DEBOUNCE_MS);
  }

  private send(): void {
    const edits = new Map(this.queued);
    this.queued.clear();
    this.sending = this.write(edits).then(() => {
      this.sending = null;
      // 发送期间又有改动，且防抖已经到点。
      if (this.queued.size > 0 && this.timer === null) this.send();
    });
  }

  private async write(edits: ReadonlyMap<string, Edit>): Promise<void> {
    const plan = planWrite(new Map([...edits].map(([key, edit]) => [key, edit.value])));
    const channels: { keys: string[]; request: () => Promise<unknown> }[] = [];
    const keysOf = (inChannel: (key: string) => boolean): string[] => [...edits.keys()].filter(inChannel);
    const { patch } = this.source.rpc.agent.preferences;

    const direct = keysOf((key) => key in plan.config);
    if (direct.length > 0) channels.push({ keys: direct, request: () => this.patchConfig(plan.config) });
    const local = keysOf((key) => key in plan.local);
    if (local.length > 0) {
      channels.push({ keys: local, request: () => replay(() => patch({ values: plan.local, sync: false })) });
    }
    const synced = keysOf((key) => !(key in plan.config) && !(key in plan.local));
    if (synced.length > 0) {
      channels.push({ keys: synced, request: () => replay(() => patch({ values: plan.synced })) });
    }

    await Promise.all(
      channels.map(async ({ keys, request }) => {
        try {
          await request();
          this.accept(keys, edits);
        } catch (error) {
          this.reject(keys, edits, error instanceof Error ? error : new Error(String(error)));
        }
      }),
    );
  }

  /** 冲突说明配置在别处改过：按新修订重放同一批值。 */
  private patchConfig(values: Record<string, string>): Promise<unknown> {
    const { config } = this.source.rpc.daemon;
    let revision = this.source.snapshot()?.daemon.config.revision ?? 0;
    return replay(
      () => config.patch({ expectedRevision: revision, values }),
      async (error) => {
        revision = error.revision ?? (await config.get()).revision;
      },
    );
  }

  private accept(keys: readonly string[], edits: ReadonlyMap<string, Edit>): void {
    for (const key of keys) {
      const edit = edits.get(key);
      if (edit === undefined) continue;
      edit.accepted = true;
      if (this.edits.get(key) === edit && sameData(edit.value, this.stored(key))) this.edits.delete(key);
      edit.settle(true);
    }
    this.refresh(keys);
    setTimeout(() => {
      for (const key of keys) {
        if (this.edits.get(key) === edits.get(key)) this.edits.delete(key);
      }
      this.refresh(keys);
    }, CONFIRM_MS);
  }

  private reject(keys: readonly string[], edits: ReadonlyMap<string, Edit>, error: Error): void {
    // 期间又改过的键以后来的值为准，不回滚。
    const current = keys.filter((key) => this.edits.get(key) === edits.get(key));
    for (const key of current) this.edits.delete(key);
    this.fail(current, error);
    for (const key of keys) edits.get(key)?.settle(false);
  }

  private listDeps(): ConfigListDeps {
    const { agent, daemon } = this.source.rpc;
    return {
      peekConfig: () => this.source.snapshot()?.daemon.config,
      getConfig: () => daemon.config.get(),
      patchConfig: (params) => daemon.config.patch(params),
      patchPreferences: async (params) => {
        const { config, preferences } = splitDirect(params.values);
        if (Object.keys(config).length > 0) await this.patchConfig(config);
        if (Object.keys(preferences).length > 0) await agent.preferences.patch({ ...params, values: preferences });
      },
    };
  }
}

/** 页面用到的部分；`sync` 只由会话调用。 */
export type SettingsAccess = Omit<Settings, "sync">;

/** 发出请求；修订冲突时先 `refresh` 再重发，最多 3 次。 */
async function replay(
  request: () => Promise<unknown>,
  refresh: (error: RpcError) => Promise<void> = () => Promise.resolve(),
): Promise<unknown> {
  for (let attempt = 0; ; attempt += 1) {
    try {
      return await request();
    } catch (error) {
      if (!isConflict(error) || attempt >= MAX_REPLAYS) throw error;
      await refresh(error);
    }
  }
}
