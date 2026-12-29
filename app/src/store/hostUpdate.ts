// 更新协议版本不同的主机。会话打不开，改用外壳的更新专用连接（CONTRACT §3.2）：
// 读出主机版本 → 检查 → 安装 → 主机重启、连接结束 → 反复重新打开会话，打开即完成。
import { signal, untracked } from "nsh";
import type { Bridge, BridgeError, HostUpdateLink } from "../bridge";
import type { UpdateStatusDto } from "../shared/protocol";
import { asBridgeError, logFailure } from "./log";

const RETRY_MS = 3000;
const RESTART_LIMIT_MS = 180_000;
/** 一轮等待最多算这么久：应用挂起期间计时器停着，那段时间不算在内。正常的一轮是间隔加连接超时，共 18 秒。 */
const STEP_LIMIT_MS = 20_000;

/**
 * - `checking`：正在连接主机、查询可用的版本；
 * - `appOlder`：主机比应用新，该更新的是应用；
 * - `unreadable`：版本相差太大，读不到主机版本，两端都要更新；
 * - `available`：可以从这里更新主机；上次失败的原因见 `status.failure` 或 `error`；
 * - `manual`：不能从这里更新，原因见 `status.manualReason`；为空表示主机所在渠道没有更高的版本；
 * - `downloading` / `installing`：进度见 `status`；
 * - `restarting`：主机正在重启，会自动重连；
 * - `timedOut`：等了 3 分钟仍未连上，应用挂起的时间不算。
 */
export type HostUpdateStage =
  | "checking"
  | "appOlder"
  | "unreadable"
  | "available"
  | "manual"
  | "downloading"
  | "installing"
  | "restarting"
  | "timedOut";

export interface HostUpdateState {
  stage: HostUpdateStage;
  hostVersion: string | null;
  status: UpdateStatusDto | null;
  /** 上次开始或取消没被主机接受的原因。 */
  error: BridgeError | null;
}

const BUSY: ReadonlySet<HostUpdateStage> = new Set(["checking", "downloading", "installing", "restarting"]);

function stageOf(status: UpdateStatusDto): HostUpdateStage {
  const { phase } = status;
  if (phase === "checking" || phase === "downloading" || phase === "installing") return phase;
  if (phase === "ready" && status.installPending) return "installing";
  if (status.manualReason != null) return "manual";
  return status.hasUpdate || phase === "failed" ? "available" : "manual";
}

export class HostUpdates {
  private readonly source: Bridge;
  private readonly reopen: (hostId: string) => Promise<BridgeError | null>;
  private readonly states = signal<ReadonlyMap<string, HostUpdateState>>(new Map());
  /** 主机 id → 正在使用的更新连接。 */
  private readonly links = new Map<string, string>();

  /** `reopen`：重新打开这台主机的会话，返回失败原因。 */
  constructor(source: Bridge, reopen: (hostId: string) => Promise<BridgeError | null>) {
    this.source = source;
    this.reopen = reopen;
    source.on("hostUpdate.status", ({ linkId, status }) => {
      const hostId = this.hostOf(linkId);
      if (hostId !== undefined) this.apply(hostId, status);
    });
    source.on("hostUpdate.closed", ({ linkId }) => {
      const hostId = this.hostOf(linkId);
      if (hostId !== undefined) this.disconnected(hostId);
    });
  }

  /** 协议版本不同的主机的更新进展；版本相同、还没连过或连不上时为 `null`。 */
  of(hostId: string): HostUpdateState | null {
    return this.states().get(hostId) ?? null;
  }

  /** 每次打开会话有结果时调用。 */
  sessionResult(hostId: string, error: BridgeError | null): void {
    const stage = this.peek(hostId)?.stage;
    if (error === null) this.forget(hostId);
    else if (stage !== undefined && BUSY.has(stage)) return;
    else if (error.code === "protocolIncompatible") void this.detect(hostId);
    else if (stage !== "timedOut") this.forget(hostId);
  }

  /** `available` 时让主机下载并安装，随后重启、自动重连；`timedOut` 时再等一轮。不拒绝。 */
  async start(hostId: string): Promise<void> {
    const state = this.peek(hostId);
    if (state?.stage === "timedOut") {
      await this.awaitRestart(hostId);
      return;
    }
    if (state?.stage !== "available") return;
    this.patch(hostId, { stage: "downloading", error: null });
    let requested = false;
    try {
      const { linkId } = await this.connect(hostId);
      if (state.status?.hasUpdate !== true) {
        // 上次检查没有成功，主机还不知道装哪个版本。
        const status = await this.check(linkId);
        if (!status.hasUpdate || stageOf(status) !== "available") {
          this.apply(hostId, status);
          return;
        }
      }
      requested = true;
      this.apply(hostId, await this.source.native.hostUpdate.install({ linkId }));
    } catch (error) {
      const reason = asBridgeError(error);
      if (requested && reason.code === "unavailable") {
        // 回答可能随主机重启一起丢失。
        this.disconnected(hostId);
      } else {
        this.patch(hostId, { stage: "available", error: reason });
        this.release(hostId);
      }
    }
  }

  /** 取消下载；已经开始安装时无法取消。不拒绝。 */
  async cancel(hostId: string): Promise<void> {
    const linkId = this.links.get(hostId);
    if (linkId === undefined) return;
    try {
      this.apply(hostId, await this.source.native.hostUpdate.cancel({ linkId }));
    } catch (error) {
      this.patch(hostId, { error: asBridgeError(error) });
    }
  }

  private async detect(hostId: string): Promise<void> {
    this.put(hostId, { stage: "checking", hostVersion: null, status: null, error: null });
    try {
      const { linkId, hostVersion, hostIsNewer } = await this.connect(hostId);
      this.patch(hostId, { hostVersion });
      if (hostIsNewer) {
        this.patch(hostId, { stage: "appOlder" });
        this.release(hostId);
      } else {
        this.apply(hostId, await this.check(linkId));
      }
    } catch (error) {
      this.release(hostId);
      if (asBridgeError(error).code === "protocolIncompatible") {
        this.patch(hostId, { stage: "unreadable" });
      } else {
        logFailure(this.source, "hostUpdate.check", error);
        this.forget(hostId);
      }
    }
  }

  private check(linkId: string): Promise<UpdateStatusDto> {
    // 预览版应用的协议可能只有预览版主机才有。
    const channel = this.source.launch.appVersion.includes("-rc.") ? "frontier" : undefined;
    return this.source.native.hostUpdate.check({ linkId, channel });
  }

  private async connect(hostId: string): Promise<HostUpdateLink> {
    const link = await this.source.native.hostUpdate.open({ hostId });
    this.release(hostId);
    this.links.set(hostId, link.linkId);
    return link;
  }

  private apply(hostId: string, status: UpdateStatusDto): void {
    const stage = stageOf(status);
    this.patch(hostId, { stage, status });
    // 只在主机还有动作时留着连接收进度；期间主机已连上的也不再需要。
    if (!BUSY.has(stage) || this.peek(hostId) === null) this.release(hostId);
  }

  private disconnected(hostId: string): void {
    this.links.delete(hostId);
    const stage = this.peek(hostId)?.stage;
    if (stage === "downloading" || stage === "installing") void this.awaitRestart(hostId);
  }

  /** 是否更新成功只看会话能不能重新打开；不重发安装。 */
  private async awaitRestart(hostId: string): Promise<void> {
    this.patch(hostId, { stage: "restarting" });
    let waited = 0;
    while (waited < RESTART_LIMIT_MS) {
      const started = Date.now();
      await new Promise((resolve) => setTimeout(resolve, RETRY_MS));
      if (this.peek(hostId)?.stage !== "restarting") return;
      const error = await this.reopen(hostId);
      if (error === null) return;
      if (error.code === "notFound") {
        this.forget(hostId);
        return;
      }
      if (error.code === "protocolIncompatible") {
        // 主机答话了但版本仍不同：还在下载、安装失败，或者换过版本，重新判断。
        await this.detect(hostId);
        return;
      }
      waited += Math.min(Date.now() - started, STEP_LIMIT_MS);
    }
    this.patch(hostId, { stage: "timedOut" });
  }

  private release(hostId: string): void {
    const linkId = this.links.get(hostId);
    if (linkId === undefined) return;
    this.links.delete(hostId);
    this.source.native.hostUpdate
      .close({ linkId })
      .catch((error: unknown) => logFailure(this.source, "hostUpdate.close", error));
  }

  private forget(hostId: string): void {
    this.release(hostId);
    if (this.peek(hostId) === null) return;
    const states = new Map(untracked(() => this.states()));
    states.delete(hostId);
    this.states.set(states);
  }

  private peek(hostId: string): HostUpdateState | null {
    return untracked(() => this.of(hostId));
  }

  private hostOf(linkId: string): string | undefined {
    for (const [hostId, link] of this.links) if (link === linkId) return hostId;
    return undefined;
  }

  private put(hostId: string, state: HostUpdateState): void {
    this.states.set(new Map(untracked(() => this.states())).set(hostId, state));
  }

  /** 期间主机已连上或被移除时状态已不在，不再写回。 */
  private patch(hostId: string, change: Partial<HostUpdateState>): void {
    const state = this.peek(hostId);
    if (state !== null) this.put(hostId, { ...state, ...change });
  }
}
