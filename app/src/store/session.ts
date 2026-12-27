// 当前主机的会话：启动、切换、断线重试，以及新建下载投到别的主机时用的临时会话。
import type { Signal } from "nsh";
import { batch, cleanup, effect, network, signal, untracked } from "nsh";
import type { Bridge, ImportUpdate } from "../bridge";
import { BridgeError, LOCAL_HOST_ID } from "../bridge";
import { RescanThrottle } from "../shared/downloads";
import type { ServiceHello } from "../shared/protocol";
import { HostSession } from "./hostSession";
import type { Hosts } from "./hosts";
import { HostImports } from "./imports";
import { asBridgeError, logFailure } from "./log";
import type { Projection, SessionPhase, SessionRevoked } from "./projection";
import type { SessionRpc } from "./rpc";
import type { SettingsAccess } from "./settings";
import type { TaskActivityListener } from "./taskJournal";
import { WireRouter } from "./wireRouter";

/** 与某台主机的一段会话，用完 `close`。 */
export interface TargetSession {
  readonly hostId: string;
  /** 外壳的会话 id，`files.submitTorrents` 要用。 */
  sessionId(): string | null;
  /** 不共用当前会话时不载入任务表：只读状态、`agentField` 与 `daemonField`，不读任务。 */
  readonly data: Projection;
  readonly rpc: SessionRpc;
  readonly settings: SettingsAccess;
  /** 这台主机还没确认的批量导入（进行中与已有结果），按到达先后。 */
  importIds(): readonly string[];
  importUpdate(importId: string): ImportUpdate | undefined;
  /** 结果已处理，之后不再列出；还没有结果时不起作用。 */
  importAck(importId: string): Promise<void>;
  close(): Promise<void>;
}

export interface TargetOptions {
  /** 当前主机也另开一条：换主机时不随旧会话关闭，批量导入要用。 */
  own?: boolean;
}

/**
 * `failed`：没有连上，原因见 `hosts.failure`；`kept`：连上了，但用户选择留在原主机；
 * `superseded`：等待期间又选了别的主机，由后一次来说。
 */
export type SwitchResult = "switched" | "failed" | "kept" | "superseded";

const UNREACHABLE: ReadonlySet<string> = new Set(["unavailable", "timeout"]);

export class Sessions {
  /** 正在打开、成功后会换过去的主机；没有时为 `null`。 */
  readonly switching = signal<string | null>(null);

  private readonly source: Bridge;
  private readonly hosts: Hosts;
  private readonly onResult: (hostId: string, error: BridgeError | null) => void;
  private readonly router: WireRouter;
  private readonly active: Signal<HostSession>;
  private readonly imports = new Map<string, HostImports>();
  private candidate: HostSession | null = null;
  private confirmSwitch: (hostId: string) => Promise<boolean> = () => Promise.resolve(true);
  private readonly throttle = new RescanThrottle();

  /** `onResult`：任何一台主机连上（`null`）或会话结束时调用。 */
  constructor(source: Bridge, hosts: Hosts, onResult: (hostId: string, error: BridgeError | null) => void) {
    this.source = source;
    this.hosts = hosts;
    this.onResult = onResult;
    this.router = new WireRouter(source);
    this.active = signal(this.create(LOCAL_HOST_ID));

    // 当前主机被移除：回到本机，外壳记住的当前主机此时也已是本机。
    effect(() => {
      const { hostId } = this.active();
      if (hosts.loaded() && hosts.get(hostId) === undefined) untracked(() => void this.adopt(LOCAL_HOST_ID));
    });
    effect(() => {
      if (network().online) untracked(() => this.wake());
    });

    const visible = signal(true);
    source.on("lifecycle", (event) => visible.set(event.visible));
    effect(() => {
      if (visible()) untracked(() => this.wake());
      // 退到后台后进程随时可能被回收。
      else void untracked(() => this.active()).settings.flush();
    });
    effect(() => {
      if (visible() && this.phase() === "ready") untracked(() => this.rescan());
    });
  }

  current(): HostSession {
    return this.active();
  }

  hostId(): string {
    return this.active().hostId;
  }

  sessionId(): string | null {
    return this.active().sessionId();
  }

  phase(): SessionPhase {
    return this.active().data.phase();
  }

  /** 会话结束的原因；仅 `failed`。 */
  error(): BridgeError | null {
    return this.active().data.error();
  }

  /** 不能发命令：显示的是最后一份数据。 */
  readonly(): boolean {
    return this.active().data.readonly();
  }

  /** 主机的版本与能力。 */
  hello(): ServiceHello | null {
    return this.active().data.hello();
  }

  /** 当前主机的协议方法；失败以 `RpcError` 拒绝。 */
  get rpc(): SessionRpc {
    return this.active().rpc;
  }

  /** 登录被撤销的原因，每来一次 `seq` 加 1；主动退出没有。换主机后为 `null`。 */
  revoked(): SessionRevoked | null {
    return this.active().data.revoked();
  }

  /**
   * 当前主机上一个任务新增的日志，每批推送调用一次；收到 `null` 要自己补取。
   * 在组件体或 `effect` 里调用，随它结束；换主机后接到新主机上。
   */
  onTaskActivity(taskId: string, listener: TaskActivityListener): void {
    effect(() => {
      const { journal } = this.active().data;
      cleanup(journal.on(taskId, listener));
    });
  }

  /** 当前主机还没确认的批量导入（进行中与已有结果），按到达先后。 */
  importIds(): readonly string[] {
    return this.active().importIds();
  }

  /** 批量导入的进度或结果；`session.importStart` 返回之前就可能已有，确认之后没有。 */
  importUpdate(importId: string): ImportUpdate | undefined {
    return this.active().importUpdate(importId);
  }

  /** 结果已处理，之后不再列出；还没有结果时不起作用。 */
  importAck(importId: string): Promise<void> {
    return this.peek().importAck(importId);
  }

  /** 取主机名册并打开上次使用的主机。失败时为 false，`phase()` 为 `failed`。 */
  async start(): Promise<boolean> {
    try {
      const hostId = await this.hosts.load();
      if (hostId !== this.peek().hostId) this.active.set(this.create(hostId));
    } catch (error) {
      this.peek().data.end(asBridgeError(error));
      return false;
    }
    return this.peek().ready();
  }

  /** `stale` 时立即重连，`failed` 时重新打开。 */
  async retry(): Promise<void> {
    if (untracked(() => this.hosts.loaded())) await this.peek().retry();
    else await this.start();
  }

  /** `confirm` 在连上目标之后、换过去之前调用；返回 false 就留在原主机。原主机被移除时不问。 */
  guardSwitch(confirm: (hostId: string) => Promise<boolean>): void {
    this.confirmSwitch = confirm;
  }

  /** 换到另一台主机。换过去之前旧主机的数据与会话都留着。 */
  async switchTo(hostId: string): Promise<SwitchResult> {
    void this.candidate?.close();
    this.candidate = null;
    this.switching.set(null);
    const previous = this.peek();
    if (hostId === previous.hostId) return (await previous.ready()) ? "switched" : "failed";

    const next = this.create(hostId);
    this.candidate = next;
    this.switching.set(hostId);
    const connected = await next.open();
    if (this.candidate !== next) return "superseded";
    const agreed = connected && (await this.confirmSwitch(hostId));
    if (this.candidate !== next) return "superseded";
    this.candidate = null;
    // 等待期间原主机可能已被移除，当前会话不一定还是开始切换时的那个。
    const replaced = this.peek();
    batch(() => {
      this.switching.set(null);
      if (agreed) this.active.set(next);
    });
    if (!agreed) {
      void next.close();
      return connected ? "kept" : "failed";
    }
    await this.hosts.remember(hostId);
    void replaced.close();
    return "switched";
  }

  /** 与指定主机的临时会话；已是当前主机时共用当前会话，除非 `own`。连不上以 `BridgeError` 拒绝。 */
  async openTarget(hostId: string, { own = false }: TargetOptions = {}): Promise<TargetSession> {
    const current = this.peek();
    const shared = !own && hostId === current.hostId;
    const target = shared ? current : this.createTemporary(hostId);
    if (!(await target.ready())) {
      const error = untracked(() => target.data.error());
      if (!shared) void target.close();
      throw error ?? new BridgeError("unavailable", "host is not connected", { retryable: true });
    }
    if (!shared) return target;
    const { sessionId, data, rpc, settings } = target;
    return {
      hostId,
      sessionId,
      data,
      rpc,
      settings,
      importIds: () => target.importIds(),
      importUpdate: (importId) => target.importUpdate(importId),
      importAck: (importId) => target.importAck(importId),
      close: () => Promise.resolve(),
    };
  }

  /** 试着连一次，返回失败原因。当前主机就地重新打开，其他主机连上即关闭。 */
  async probe(hostId: string): Promise<BridgeError | null> {
    const current = this.peek();
    const target = hostId === current.hostId ? current : this.createTemporary(hostId);
    await target.open();
    const error = untracked(() => target.data.error());
    if (target !== current) void target.close();
    return error;
  }

  /** 主机的地址或密钥变了。 */
  reconnect(hostId: string): void {
    const current = this.peek();
    if (hostId === current.hostId) void current.open();
  }

  private peek(): HostSession {
    return untracked(() => this.active());
  }

  private create(hostId: string): HostSession {
    const options = { hostId, imports: this.importsOf(hostId), tables: true };
    return new HostSession(this.source, this.router, options, (error) => this.onResult(hostId, error));
  }

  /** 只发命令、不显示任务的会话。 */
  private createTemporary(hostId: string): HostSession {
    const options = { hostId, imports: this.importsOf(hostId), tables: false };
    return new HostSession(this.source, this.router, options, (error) => {
      // 当前主机连得怎样以当前会话为准。
      if (hostId !== this.peek().hostId) this.onResult(hostId, error);
    });
  }

  private importsOf(hostId: string): HostImports {
    let imports = this.imports.get(hostId);
    if (imports === undefined) {
      imports = new HostImports();
      this.imports.set(hostId, imports);
    }
    return imports;
  }

  /** 直接换过去，不管连不连得上。 */
  private adopt(hostId: string): Promise<boolean> {
    const previous = this.peek();
    this.active.set(this.create(hostId));
    void previous.close();
    return this.peek().open();
  }

  /** 回到前台或换了网络：不等退避，立即重连。 */
  private wake(): void {
    const phase = this.phase();
    if (phase === "stale" || (phase === "failed" && UNREACHABLE.has(this.error()?.code ?? ""))) void this.retry();
  }

  /** 应用不在前台时文件可能被移走或删掉，主机空闲时不会自己扫描。 */
  private rescan(): void {
    const decision = this.throttle.request(Date.now());
    if (decision.kind === "now") {
      this.sendRescan();
    } else if (decision.kind === "after") {
      setTimeout(() => {
        this.throttle.trailingFired(Date.now());
        this.sendRescan();
      }, decision.delayMs);
    }
  }

  private sendRescan(): void {
    this.peek()
      .rpc.daemon.task.rescan()
      .catch((error: unknown) => logFailure(this.source, "daemon.task.rescan", error));
  }
}
