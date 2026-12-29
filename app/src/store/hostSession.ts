// 与一台主机的会话：打开、结束后重开、关闭；收到的 `wire` 批交给投影。
import { batch, signal, untracked } from "nsh";
import type { Bridge, ImportUpdate, WireItem } from "../bridge";
import { BridgeError } from "../bridge";
import type { RpcCall } from "../shared/methods";
import { transportError } from "../shared/reducer";
import type { HostImports } from "./imports";
import { asBridgeError, logFailure } from "./log";
import { Projection } from "./projection";
import { SessionRpc } from "./rpc";
import { Settings } from "./settings";
import type { WireReceiver, WireRouter } from "./wireRouter";

export interface HostSessionOptions {
  hostId: string;
  /** 这台主机的导入记录，几条会话共用。 */
  imports: HostImports;
  /** 见 `Projection`。 */
  tables: boolean;
}

export class HostSession implements WireReceiver {
  readonly hostId: string;
  readonly data: Projection;
  readonly rpc: SessionRpc;
  readonly settings: Settings;
  /** 外壳的会话 id；没有打开时为 `null`，重新打开后会变。 */
  readonly sessionId = signal<string | null>(null);

  private readonly source: Bridge;
  private readonly router: WireRouter;
  private readonly imports: HostImports;
  private readonly onResult: (error: BridgeError | null) => void;
  private attempt: Promise<boolean> | null = null;
  private arrived: (connected: boolean) => void = () => {};
  /** 已通报的结果；`null` = 正在打开，还没有结果。 */
  private reported: boolean | null = null;
  private closed = false;

  /** `onResult`：连上（`null`）或会话结束（原因）时各调用一次。 */
  constructor(
    source: Bridge,
    router: WireRouter,
    { hostId, imports, tables }: HostSessionOptions,
    onResult: (error: BridgeError | null) => void,
  ) {
    this.source = source;
    this.router = router;
    this.hostId = hostId;
    this.imports = imports;
    this.data = new Projection(tables);
    this.onResult = onResult;
    this.rpc = new SessionRpc(this.call);
    this.settings = new Settings({
      rpc: this.rpc,
      snapshot: () => this.data.current,
      readonly: () => untracked(() => this.data.readonly()),
    });
  }

  /** 打开会话并等到首份快照；已有的数据保留到那时。失败时为 false，原因在 `data.error()`。 */
  open(): Promise<boolean> {
    this.attempt ??= new Promise<boolean>((resolve) => {
      this.arrived = resolve;
      void this.connect();
    }).finally(() => {
      this.attempt = null;
    });
    return this.attempt;
  }

  /** 有数据可用即为 true；没有打开过或已经结束时先打开。 */
  ready(): Promise<boolean> {
    const phase = untracked(() => this.data.phase());
    return phase === "connecting" || phase === "failed" ? this.open() : Promise.resolve(true);
  }

  /** 断线时不等退避、立即重连；会话已结束时重新打开。 */
  async retry(): Promise<void> {
    const sessionId = untracked(() => this.sessionId());
    if (sessionId === null || untracked(() => this.data.phase()) === "failed") {
      await this.open();
      return;
    }
    try {
      await this.source.native.session.retry({ sessionId });
    } catch (error) {
      logFailure(this.source, "session.retry", error);
    }
  }

  /** 这台主机还没确认的批量导入（进行中与已有结果），按到达先后。 */
  importIds(): readonly string[] {
    return this.imports.ids();
  }

  /** 批量导入的进度或结果；`session.importStart` 返回之前就可能已有，确认之后没有。 */
  importUpdate(importId: string): ImportUpdate | undefined {
    return this.imports.read(importId);
  }

  /** 结果已处理，之后不再列出；还没有结果时不起作用。 */
  async importAck(importId: string): Promise<void> {
    if (!this.imports.acknowledge(importId)) return;
    try {
      await this.rpc.call("session.importAck", { importId });
    } catch (error) {
      logFailure(this.source, "session.importAck", error);
    }
  }

  /** 先发出还在等待的设置改动与各域登记的内容，再关闭。 */
  async close(): Promise<void> {
    this.closed = true;
    this.arrived(false);
    await Promise.all([this.settings.flush(), ...[...this.rpc.beforeClose].map((finish) => finish())]);
    await this.release();
  }

  opened(sessionId: string): void {
    this.sessionId.set(sessionId);
    this.imports.attach();
    if (this.closed) void this.release();
  }

  receive(items: readonly WireItem[]): void {
    // 同一次更新：读设置的地方不能看到新快照配旧设置。
    batch(() => {
      for (const item of items) if (item.t === "import") this.imports.receive(item.importId, item.update);
      this.data.apply(items);
      this.settings.sync();
    });
    this.settle();
  }

  ended(): void {
    this.data.end(new BridgeError("unavailable", "session ended", { retryable: true }));
    this.settle();
  }

  private async connect(): Promise<void> {
    this.reported = null;
    await this.release();
    this.data.restart();
    try {
      await this.router.open(this.hostId, this);
    } catch (error) {
      this.data.end(asBridgeError(error));
      this.settle();
    }
  }

  /** 只在收到推送或打开失败之后调用：此时有数据即为连上。 */
  private settle(): void {
    const error = untracked(() => this.data.error());
    const connected = error === null && this.data.current !== null;
    if ((error === null && !connected) || this.reported === connected) return;
    this.reported = connected;
    if (!this.closed) this.onResult(error);
    this.arrived(connected);
  }

  private async release(): Promise<void> {
    const sessionId = untracked(() => this.sessionId());
    if (sessionId === null) return;
    this.sessionId.set(null);
    this.imports.detach();
    try {
      await this.router.close(sessionId);
    } catch (error) {
      logFailure(this.source, "session.close", error);
    }
  }

  private readonly call: RpcCall = (method, params) => {
    const sessionId = untracked(() => this.sessionId());
    if (sessionId === null) {
      return Promise.reject(transportError("host is not connected", "unavailable", "notSent", method));
    }
    return this.source.native.core.invoke({ sessionId, method, params });
  };
}
