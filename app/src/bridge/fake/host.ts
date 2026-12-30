// 假外壳：CONTRACT §3 的内存实现。供 `nsh test` 与没有外壳的开发运行使用，发布构建不含本文件。
import type { HostPort } from "../call";
import { BridgeError } from "../error";
import type {
  CaptureRequest,
  HostCallName,
  HostCalls,
  HostEventMap,
  HostEventName,
  LaunchParams,
  SavedHost,
} from "../types";
import { LOCAL_HOST_ID } from "../types";
import { createDeviceCalls, storageOf } from "./device";
import { FakeCore } from "./core";
import { FakeHostUpdates } from "./hostUpdate";

export interface FakeHostOverrides {
  /** 覆盖启动参数。 */
  params?: Partial<LaunchParams>;
  /** 样例数据的「现在」，Unix 毫秒；默认真实时间。 */
  now?: number;
  /** 已保存的主机；默认「书房 NAS」与连不上的「工作站」。 */
  hosts?: SavedHost[];
  /** 启动时的当前主机；默认本机。 */
  currentId?: string;
  /** `wire` 首批先于 `session.open` 的返回值到达。 */
  earlyWire?: boolean;
  /** `app.ready` 之后每秒自动推进传输（没有外壳的开发运行）。 */
  autoplay?: boolean;
}

/** 调用的处理函数；抛错或拒绝即失败。 */
type Handler<K extends HostCallName> = (
  args: HostCalls[K]["args"],
) => HostCalls[K]["result"] | Promise<HostCalls[K]["result"]>;

export type FakeHandlers = { [K in HostCallName]: Handler<K> };

export interface FakeCallRecord {
  /** 调用名；`core.invoke` 记为协议方法名。 */
  name: string;
  args: unknown;
}

export interface FakeHost {
  /** 同一个 JS 环境里直接装入 bridge 的端口。 */
  port: HostPort;
  /** `open(entry, { host: { params, handlers } })` 的两半。 */
  params: LaunchParams;
  handlers: Record<string, (args: unknown) => Promise<unknown>>;
  /** 收到的全部调用，按先后。 */
  calls: FakeCallRecord[];
  /** 某个调用或协议方法收到过的参数。 */
  argsOf<T>(name: string): T[];
  /** 某台主机的内存核心；首次取用时按样例建立。 */
  core(hostId?: string): FakeCore;
  /** 打开着的会话数，按主机。 */
  sessions(hostId: string): number;
  /** 协议与应用不同的主机，以及它们的更新连接。 */
  updates: FakeHostUpdates;
  /** 发一个外壳事件。 */
  emit<K extends HostEventName>(name: K, data: HostEventMap[K]): void;
  /** 旁听外壳事件：`open` 方式下由测试转给 `app.host.send`。 */
  onEmit(listener: (name: string, data: unknown) => void): () => void;
  /** 让接下来 `times` 次调用（或协议方法）失败；`Infinity` = 直到 `heal`。 */
  fail(name: string, error: BridgeError, times?: number): void;
  heal(name: string): void;
  /** 让某个调用（或协议方法）停住，直到调用返回的函数。 */
  hold(name: string): () => void;
}

export const SAMPLE_HOSTS: SavedHost[] = [
  { id: "nas", name: "书房 NAS", endpoint: "192.168.1.20:17800", linkFingerprint: null },
  { id: "desk", name: "工作站", endpoint: "192.168.1.31:17800", linkFingerprint: "b04e77d1" },
];

const COMMON = {
  appVersion: "0.9.0",
  flavor: "full",
  surface: "main",
  prefs: {},
  locale: null,
  systemLocales: ["zh-Hans-CN", "en-US"],
} as const;

/** 各平台缺省的启动参数；没有写平台时按 Android。 */
const DEFAULT_PARAMS: Record<LaunchParams["platform"], LaunchParams> = {
  android: { ...COMMON, platform: "android", osVersion: "16", apiLevel: 36, deviceName: "Pixel 10", systemLocales: [...COMMON.systemLocales] },
  ios: { ...COMMON, platform: "ios", osVersion: "27.2", apiLevel: null, deviceName: "iPhone", systemLocales: [...COMMON.systemLocales] },
};

/** 一条空白的唤起请求，按需改字段。 */
export function sampleCapture(patch: Partial<CaptureRequest> & { id: string }): CaptureRequest {
  return {
    source: "share",
    links: [{ url: "https://files.example.com/archive.zip", fileName: null, size: null }],
    text: null,
    saveDir: null,
    saveDirState: "none",
    userAgent: null,
    referer: null,
    cookies: null,
    headers: {},
    hlsHint: false,
    torrentTokens: [],
    suggestedTarget: null,
    routingError: null,
    failure: null,
    ...patch,
  };
}

/** 数据过一遍 JSON，与真外壳一样不共享对象。 */
function copy(value: unknown): unknown {
  return value === undefined ? null : JSON.parse(JSON.stringify(value));
}

/** 与 NSH `host.call` 相同的失败形状：消息是 JSON 文本。 */
function hostFailure(error: unknown): Error {
  if (!(error instanceof BridgeError)) return error instanceof Error ? error : new Error(String(error));
  const text = JSON.stringify({ code: error.code, message: error.message, text: error.text ?? undefined, data: error.data ?? null });
  return Object.assign(new Error(text), { code: "ERR_NSH_HOST_ERROR" });
}

export function createFakeHost(overrides: FakeHostOverrides = {}): FakeHost {
  const params: LaunchParams = { ...DEFAULT_PARAMS[overrides.params?.platform ?? "android"], ...overrides.params };
  const now = overrides.now ?? Date.now();
  let hosts = [...(overrides.hosts ?? SAMPLE_HOSTS)];
  let currentId = overrides.currentId ?? LOCAL_HOST_ID;

  const calls: FakeCallRecord[] = [];
  const cores = new Map<string, FakeCore>();
  const sessions = new Map<string, { hostId: string; stop: () => void }>();
  const failures = new Map<string, { error: BridgeError; left: number }>();
  const holds = new Map<string, Promise<void>>();
  const listeners = new Map<string, Set<(data: unknown) => void>>();
  const observers = new Set<(name: string, data: unknown) => void>();
  let opened = 0;

  function core(hostId: string = LOCAL_HOST_ID): FakeCore {
    let found = cores.get(hostId);
    if (found === undefined) {
      const saveDir = hostId === LOCAL_HOST_ID ? storageOf(params.platform).downloads : "/volume1/downloads";
      found = new FakeCore(hostId, { now, flavor: params.flavor, saveDir });
      if (overrides.autoplay) found.serveDetails();
      cores.set(hostId, found);
    }
    return found;
  }

  function emit<K extends HostEventName>(name: K, data: HostEventMap[K]): void {
    const payload = copy(data);
    for (const observer of [...observers]) observer(name, payload);
    for (const listener of [...(listeners.get(name) ?? [])]) listener(payload);
  }

  const updates = new FakeHostUpdates(params.appVersion, emit);

  function announceHosts(): void {
    emit("hosts.changed", { hosts, currentId });
  }

  function savedHost(id: string): SavedHost {
    const host = hosts.find((item) => item.id === id);
    if (host === undefined) throw new BridgeError("notFound", `host ${id} is not saved`);
    return host;
  }

  function closeSession(sessionId: string): void {
    sessions.get(sessionId)?.stop();
    sessions.delete(sessionId);
  }

  const handlers: FakeHandlers = {
    ...createDeviceCalls(params, emit),
    ...updates.handlers(),

    "session.open": ({ hostId }) => {
      if (hostId !== LOCAL_HOST_ID) savedHost(hostId);
      updates.requireSameProtocol(hostId);
      opened += 1;
      const sessionId = `s${opened}`;
      const target = core(hostId);
      const send = (items: unknown): void => emit("wire", { sessionId, batch: JSON.stringify(items) });
      const attach = (): void => {
        for (const items of target.attachBatches()) send(items);
        const stop = target.subscribe((items) => {
          send(items);
          // 致命错误之后 Rust 不再有下一批，会话结束。
          if (items.some((item) => item.t === "fatal")) {
            closeSession(sessionId);
            emit("wire.end", { sessionId });
          }
        });
        sessions.set(sessionId, { hostId, stop });
      };
      sessions.set(sessionId, { hostId, stop: () => {} });
      if (overrides.earlyWire) attach();
      else {
        queueMicrotask(() => {
          if (sessions.has(sessionId)) attach();
        });
      }
      return { sessionId };
    },
    "session.close": ({ sessionId }) => {
      closeSession(sessionId);
      return null;
    },
    "session.retry": ({ sessionId }) => {
      const session = sessions.get(sessionId);
      if (session !== undefined) core(session.hostId).reconnect();
      return null;
    },
    "core.invoke": async ({ sessionId, method, params: args }) => {
      const session = sessions.get(sessionId);
      if (session === undefined) {
        throw new BridgeError("unavailable", "session is closed", { retryable: true, dispatchNotDelivered: true });
      }
      return JSON.stringify((await core(session.hostId).invoke(method, args)) ?? null);
    },

    "hosts.list": () => ({ hosts, currentId }),
    "hosts.add": ({ name, endpoint, linkFingerprint }) => {
      const host: SavedHost = {
        id: `host-${hosts.length + 1}`,
        name: name || endpoint,
        endpoint,
        linkFingerprint: linkFingerprint ?? null,
      };
      hosts = [...hosts, host];
      announceHosts();
      return { host };
    },
    "hosts.update": ({ id, name, endpoint }) => {
      const host = { ...savedHost(id), ...(name === undefined ? {} : { name }), ...(endpoint === undefined ? {} : { endpoint }) };
      hosts = hosts.map((item) => (item.id === id ? host : item));
      announceHosts();
      return { host };
    },
    "hosts.remove": ({ id }) => {
      savedHost(id);
      hosts = hosts.filter((item) => item.id !== id);
      if (currentId === id) currentId = LOCAL_HOST_ID;
      announceHosts();
      return null;
    },
    "hosts.setCurrent": ({ id }) => {
      if (id !== LOCAL_HOST_ID) savedHost(id);
      currentId = id;
      announceHosts();
      return null;
    },

    "app.ready": () => {
      if (overrides.autoplay) {
        setInterval(() => {
          for (const item of cores.values()) item.advance(1000);
        }, 1000);
      }
      return null;
    },
  };

  /** 固定的样例故障：「工作站」连不上，用来看失败时的界面。 */
  failures.set("session.open:desk", {
    error: new BridgeError("unavailable", "connect ECONNREFUSED", { retryable: true }),
    left: Infinity,
  });

  function takeFailure(name: string): BridgeError | null {
    const failure = failures.get(name);
    if (failure === undefined) return null;
    failure.left -= 1;
    if (failure.left <= 0) failures.delete(name);
    return failure.error;
  }

  async function handle(name: string, input: unknown): Promise<unknown> {
    const args = copy(input);
    // 协议方法按方法名记录与注入；打开会话还可以按主机注入（`session.open:<hostId>`）。
    let label = name;
    let recorded = args;
    if (name === "core.invoke") {
      const request = args as { method: string; params?: unknown };
      label = request.method;
      recorded = request.params ?? null;
    }
    calls.push({ name: label, args: recorded });
    await holds.get(label);
    const failure =
      takeFailure(label) ??
      (name === "session.open" ? takeFailure(`session.open:${(args as { hostId: string }).hostId}`) : null);
    if (failure !== null) throw hostFailure(failure);
    const handler = handlers[name as HostCallName] as ((args: unknown) => unknown) | undefined;
    if (handler === undefined) throw hostFailure(new BridgeError("unsupported", `no handler for ${name}`));
    try {
      return copy(await handler(args));
    } catch (error) {
      throw hostFailure(error);
    }
  }

  return {
    params,
    port: {
      params,
      call: (name, args) => handle(name, args),
      on(name, listener) {
        const group = listeners.get(name) ?? new Set();
        group.add(listener);
        listeners.set(name, group);
        return () => {
          group.delete(listener);
        };
      },
    },
    handlers: Object.fromEntries(
      Object.keys(handlers).map((name) => [name, (args: unknown) => handle(name, args)]),
    ),
    calls,
    argsOf: <T>(name: string) => calls.filter((call) => call.name === name).map((call) => call.args as T),
    core,
    sessions: (hostId) => [...sessions.values()].filter((session) => session.hostId === hostId).length,
    updates,
    emit,
    onEmit(listener) {
      observers.add(listener);
      return () => {
        observers.delete(listener);
      };
    },
    fail: (name, error, times = 1) => {
      failures.set(name, { error, left: times });
    },
    heal: (name) => {
      failures.delete(name);
    },
    hold(name) {
      let release = (): void => {};
      holds.set(
        name,
        new Promise<void>((resolve) => {
          release = resolve;
        }),
      );
      return () => {
        holds.delete(name);
        release();
      };
    },
  };
}
