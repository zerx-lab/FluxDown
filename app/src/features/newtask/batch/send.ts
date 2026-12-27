// 把一批链接交给一台主机。一次放得下的直接建（界线同 Web）；更多的交给核心分批建，进度与结果由会话推送。
import { effect, signal, untracked } from "nsh";
import type { ImportSummary } from "../../../bridge";
import { type ImportProgress, type ItemOutcome, runImport } from "../../../shared/links";
import type { CreateTaskItem, CreateTaskRequest } from "../../../shared/protocol";
import type { TargetSession } from "../../../store";
import { answered } from "../deadline";
import { hostDefaults } from "../defaults";
import type { Failure } from "./records";
import type { BatchItem } from "./types";

export interface Retry {
  attempt: number;
  max: number;
  /** 重试的时刻，毫秒。 */
  at: number;
}

export interface Progress {
  /** 已有结论的条目数，含失败的。 */
  done: number;
  failed: number;
  retry: Retry | null;
}

export interface Ending {
  /** 没有确认成功的条目，按提交时的序号。 */
  missed: readonly number[];
  /** 其中有的可能已经建好，放回之前要核对。 */
  unsure: boolean;
  failure: Failure | null;
  stopped: boolean;
  /** 能确定的新任务；由核心分批建的没有。 */
  taskIds: readonly string[];
}

const retryAt = (attempt: number, max: number, seconds: number): Retry => ({ attempt, max, at: Date.now() + seconds * 1000 });

/** 会话已经结束或关闭：不再有推送，请求也发不出去。断线重连中的不算。 */
export const hasEnded = (target: TargetSession): boolean => target.sessionId() === null || target.data.phase() === "failed";

function split(items: readonly BatchItem[]): { common: CreateTaskRequest; entries: CreateTaskItem[] } {
  return {
    common: { ...items[0]!.request, url: "", fileName: "", checksum: "" },
    entries: items.map(({ request: { url, fileName = "", checksum = "" }, hlsHint = false, nameIsHint = false }) => ({
      url,
      fileName,
      checksum,
      hlsHint,
      nameIsHint,
    })),
  };
}

// -- 直接建 --

/** 没有等到回执时可能已经建好。 */
function mayExist(outcome: ItemOutcome): boolean {
  if (outcome.status !== "failed") return outcome.status === "notSubmitted";
  return outcome.error.code === "unavailable" || outcome.error.code === "timeout";
}

/** 没有回执时用同一个 `id` 重发，主机不会重复建。不拒绝。 */
export async function createAtOnce(
  id: string,
  { data, rpc }: TargetSession,
  items: readonly BatchItem[],
  signal: AbortSignal,
  onProgress: (progress: Progress) => void,
): Promise<Ending> {
  const { common, entries } = split(items);
  const { outcomes, firstError, cancelled } = await runImport({
    common,
    items: entries,
    categoryRoute: items[0]!.routed ? untracked(() => hostDefaults(data, "").route) : null,
    call: (params) => answered(rpc.daemon.task.createMany(params)),
    sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
    signal,
    newBatchId: () => id,
    onProgress: ({ done, failed, retry }: ImportProgress) =>
      onProgress({ done, failed, retry: retry === null ? null : retryAt(retry.attempt, retry.max, retry.delaySeconds) }),
  });
  return {
    missed: outcomes.flatMap(({ status }, index) => (status === "created" ? [] : [index])),
    unsure: outcomes.some(mayExist),
    failure: firstError === null ? null : { code: firstError.code, reason: firstError.reason ?? null },
    stopped: cancelled,
    taskIds: outcomes.flatMap((outcome) => (outcome.status === "created" ? [outcome.taskId] : [])),
  };
}

// -- 由核心分批建 --

/** 返回导入编号。分类目录由核心按主机当时的规则决定。 */
export async function beginImport({ rpc }: TargetSession, items: readonly BatchItem[]): Promise<string> {
  const { common, entries } = split(items);
  const offered = items[0]!.routed ? { offeredSaveDir: common.saveDir ?? "" } : {};
  const batches = [{ common: { ...common, ...offered }, items: entries }];
  const { importId } = await rpc.call<{ importId: string }>("session.importStart", { batches });
  return importId;
}

interface Watch {
  id: string;
  target: TargetSession;
  onProgress: (progress: Progress) => void;
  end: (summary: ImportSummary | null) => void;
}

const watches = signal<readonly Watch[]>([]);

// 组件之外的 `effect` 没有谁来停止，所以只有一个。
effect(() => {
  for (const watch of watches()) look(watch);
});

function look(watch: Watch): void {
  const update = watch.target.importUpdate(watch.id);
  const ended = hasEnded(watch.target);
  untracked(() => {
    if (update?.kind === "finished" || ended) {
      watches.update((all) => all.filter((other) => other !== watch));
      watch.end(update?.kind === "finished" ? update.summary : null);
    } else if (update !== undefined) {
      const { done, failed, retry } = update.progress;
      watch.onProgress({ done, failed, retry: retry === null ? null : retryAt(retry.attempt, retry.max, retry.delaySecs) });
    }
  });
}

/** 等到有结果；还没有结果会话就结束了时为 null。不拒绝。 */
export async function followImport(
  id: string,
  target: TargetSession,
  onProgress: (progress: Progress) => void,
): Promise<Ending | null> {
  const summary = await new Promise<ImportSummary | null>((end) => {
    watches.update((all) => [...all, { id, target, onProgress, end }]);
  });
  if (summary === null) return null;
  const { unfinished, firstError, cancelled } = summary;
  return {
    missed: unfinished,
    // 结果里只有合计，分不清哪些是主机拒绝的、哪些没有回执。
    unsure: unfinished.length > 0,
    failure: firstError === null ? null : { code: firstError.code, reason: firstError.reason ?? null },
    stopped: cancelled,
    taskIds: [],
  };
}
