// 更新协议相同的主机：经它自己的会话调用 `agent.update.*`；协议不同的走 `store/hostUpdate`。
// 安装时主机重启、会话断开，进展因此留在页面之外：离开主机页再回来，看到的还是同一次更新。
import { effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import type { BridgeError } from "../../bridge";
import { t } from "../../i18n";
import type { ServiceHello, UpdateStatusDto } from "../../shared/protocol";
import type { RpcError } from "../../shared/reducer";
import { router, toast } from "../../shell";
import { hosts, hostUpdate, session, type TargetSession } from "../../store";
import { readInfo, rememberInfo } from "./info";
import { answerLost, type HostLink } from "./link";

const POLL_MS = 1_000;
const REOPEN_MS = 3_000;
/** 主机这么久没有回来就不再等。 */
const RESTART_LIMIT_MS = 180_000;
/** 一轮等待最多算这么久：应用挂起期间计时器停着，那段时间不算在内。 */
const STEP_LIMIT_MS = 20_000;

export interface UpdateRun {
  /** `updating`：主机在下载或安装；`restarting`：主机失联，等它回来。 */
  stage: "updating" | "restarting";
  /** 更新前的版本。 */
  from: string;
  /** 更新前主机那次启动的编号；变了就是重启过。 */
  instanceId: string;
}

export type UpdateProblem =
  /** 主机没有接受。 */
  | { kind: "refused"; error: RpcError | BridgeError }
  /** 重启过，版本没有变。 */
  | { kind: "unchanged" }
  /** 3 分钟没有回来；凭 `run` 接着等。 */
  | { kind: "timedOut"; run: UpdateRun };

const runs = signal<ReadonlyMap<string, UpdateRun>>(new Map());
const problems = signal<ReadonlyMap<string, UpdateProblem>>(new Map());
/** 正显示着的主机页：没有成功的原因已经写在页面上，不再用提示条。 */
const onScreen = new Set<string>();

export const updateRun = (hostId: string): UpdateRun | undefined => runs().get(hostId);

/** 上一次从这里更新没有成功的原因；再次更新时清除。 */
export const updateProblem = (hostId: string): UpdateProblem | undefined => problems().get(hostId);

/** 用户已经要求安装，主机还没有做完。 */
export function isUpdating({ phase, installPending }: UpdateStatusDto): boolean {
  return phase === "installing" || (installPending && phase !== "failed" && phase !== "available");
}

/** 主机页的组件体内调用。`active` 期间由页面说明结果。 */
export function useUpdateResults(hostId: () => string, active: () => boolean, link: HostLink): void {
  // 等过了时限主机才自己回来：超时的说明作废。
  effect(() => {
    if (link.data()?.readonly() !== false) return;
    const id = hostId();
    if (updateProblem(id)?.kind === "timedOut") untracked(() => setProblem(id, null));
  });
  effect(() => {
    if (!active()) return;
    const id = hostId();
    onScreen.add(id);
    return () => {
      onScreen.delete(id);
    };
  });
}

function setRun(hostId: string, run: UpdateRun | null): void {
  const next = new Map(untracked(runs));
  if (run === null) next.delete(hostId);
  else if (next.get(hostId)?.stage === run.stage) return;
  else next.set(hostId, run);
  runs.set(next);
}

function setProblem(hostId: string, problem: UpdateProblem | null): void {
  const next = new Map(untracked(problems));
  if (problem !== null) next.set(hostId, problem);
  else if (!next.delete(hostId)) return;
  problems.set(next);
}

function fail(hostId: string, problem: UpdateProblem | null): void {
  setRun(hostId, null);
  setProblem(hostId, problem);
  Haptics.notification("error");
  if (onScreen.has(hostId)) return;
  const name = untracked(() => hosts.name(hostId));
  toast.show({
    tone: "error",
    text: problem?.kind === "timedOut" ? t("appHostUnreachable", { name }) : t("appHostUpdateFailed", { name }),
    action: { label: t("appView"), onPress: () => router.open({ name: "host", hostId }, "devices") },
  });
}

/** 主机连着：更新还在进行时返回 false，否则记下结果。`before` 是开始之前的状态，还没变就是主机的回应没有推到。 */
function settled(hostId: string, run: UpdateRun, { data }: TargetSession, before: UpdateStatusDto | undefined): boolean {
  const hello = untracked(() => data.hello());
  const status = data.current?.update;
  if (hello === null || status === undefined || status === before) return false;
  if (hello.serviceVersion !== run.from) {
    setRun(hostId, null);
    const info = untracked(() => readInfo(data));
    if (info !== null) rememberInfo(hostId, info);
    Haptics.notification("success");
    toast.show({ text: t("appHostUpdated", { name: untracked(() => hosts.name(hostId)), version: hello.serviceVersion }) });
    return true;
  }
  if (isUpdating(status)) return false;
  // 失败原因在 `status` 里；没有失败又没有重启过，就是取消了。
  if (status.phase === "failed") fail(hostId, null);
  else if (hello.instanceId !== run.instanceId) fail(hostId, { kind: "unchanged" });
  else setRun(hostId, null);
  return true;
}

// NSH 的类型库没有 `Promise.withResolvers`。
const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

async function follow(hostId: string, first: TargetSession | null, before?: UpdateStatusDto): Promise<void> {
  let target = first;
  let waited = 0;
  try {
    for (;;) {
      const started = Date.now();
      await sleep(target === null ? REOPEN_MS : POLL_MS);
      const run = untracked(() => updateRun(hostId));
      if (run === undefined) return;
      const refused = untracked(() => hosts.failure(hostId))?.code === "unauthorized";
      // 主机已移除；或者新版本换了协议、不再接受密钥，页面上另有说明。
      if (refused || untracked(() => hosts.get(hostId) === undefined || hostUpdate.of(hostId) !== null)) {
        setRun(hostId, null);
        return;
      }
      const connection = target;
      if (connection !== null && !untracked(() => connection.data.readonly())) {
        if (settled(hostId, run, connection, before)) return;
        waited = 0;
        setRun(hostId, { ...run, stage: "updating" });
        continue;
      }
      if (waited >= RESTART_LIMIT_MS) {
        fail(hostId, { kind: "timedOut", run });
        return;
      }
      setRun(hostId, { ...run, stage: "restarting" });
      // `stale` 时外壳自己会重连，结束了的才要重新打开。
      if (connection === null || untracked(() => connection.data.phase()) === "failed") {
        void connection?.close();
        // 连不上的原因已经记在 `hosts.failure` 里。
        target = await session.openTarget(hostId, { own: true }).catch(() => null);
      }
      waited += Math.min(Date.now() - started, STEP_LIMIT_MS);
    }
  } finally {
    void target?.close();
  }
}

/** 让主机下载、安装并重启，等它换上新版本。不拒绝；没有成功的原因见 {@link updateProblem}。 */
export async function runUpdate(hostId: string, { serviceVersion, instanceId }: ServiceHello): Promise<void> {
  if (untracked(() => updateRun(hostId)) !== undefined) return;
  setProblem(hostId, null);
  setRun(hostId, { stage: "updating", from: serviceVersion, instanceId });
  let target: TargetSession | null = null;
  let before: UpdateStatusDto | undefined;
  try {
    // 单独开一条：离开主机页或切换主机都不影响它。
    target = await session.openTarget(hostId, { own: true });
    before = target.data.current?.update;
    await target.rpc.agent.update.install();
  } catch (error) {
    // 答复可能随主机重启一起丢了，那样就接着等它回来。
    if (target === null || !answerLost(error)) {
      void target?.close();
      fail(hostId, { kind: "refused", error: error as RpcError | BridgeError });
      return;
    }
  }
  await follow(hostId, target, before);
}

/** 3 分钟没有回来之后，再等一轮。 */
export async function waitAgain(hostId: string): Promise<void> {
  const problem = untracked(() => updateProblem(hostId));
  if (problem?.kind !== "timedOut" || untracked(() => updateRun(hostId)) !== undefined) return;
  setProblem(hostId, null);
  setRun(hostId, { ...problem.run, stage: "restarting" });
  await follow(hostId, null);
}
