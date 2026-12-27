// 任务的做种停止条件。旧主机保存后不推送新值，快照会一直停在旧值：
// 保存成功的值先留在这里，直到快照里的那一项发生变化（跟上了，或被别处改掉）。
import { effect, signal } from "nsh";
import { SEED_LIMIT_INHERIT, type TaskDto } from "../../../shared/protocol";
import type { PageHost } from "../../../shell";
import { session, task } from "../../../store";

export interface SeedLimits {
  ratioLimitMilli: number;
  postRatioLimitMilli: number;
  seedTimeLimitMinutes: number;
  inactiveTimeLimitMinutes: number;
}
export type SeedLimitId = keyof SeedLimits;

type Source = Pick<
  TaskDto,
  "seedRatioLimitMilli" | "seedPostRatioLimitMilli" | "seedTimeLimitMinutes" | "seedInactiveTimeLimitMinutes"
>;

interface Saved {
  hostId: string;
  taskId: string;
  id: SeedLimitId;
  /** 保存时快照里的值；快照还是它，就是没有跟上。 */
  stale: number;
  value: number;
}

const saved = signal<readonly Saved[]>([]);

const rawLimits = (source: Partial<Source> = {}): SeedLimits => ({
  ratioLimitMilli: source.seedRatioLimitMilli ?? SEED_LIMIT_INHERIT,
  postRatioLimitMilli: source.seedPostRatioLimitMilli ?? SEED_LIMIT_INHERIT,
  seedTimeLimitMinutes: source.seedTimeLimitMinutes ?? SEED_LIMIT_INHERIT,
  inactiveTimeLimitMinutes: source.seedInactiveTimeLimitMinutes ?? SEED_LIMIT_INHERIT,
});

// 跟上之后立即忘掉：以后别处把它改回原值时，不能再显示这里的。
effect(() => {
  const all = saved();
  if (all.length === 0) return;
  const hostId = session.hostId();
  const kept = all.filter((item) => {
    if (item.hostId !== hostId) return true;
    const owner = task(item.taskId);
    return owner === undefined || rawLimits(owner)[item.id] === item.stale;
  });
  if (kept.length !== all.length) saved.set(kept);
});

/** `source` 里的停止条件，还没跟上的项换成已保存的值。`hostId` 是任务所在的主机。 */
export function seedLimitsOf(hostId: string, taskId: string, source?: Source): SeedLimits {
  const limits = rawLimits(source);
  for (const item of saved()) {
    if (item.hostId === hostId && item.taskId === taskId && limits[item.id] === item.stale) limits[item.id] = item.value;
  }
  return limits;
}

/** 改一项。协议要求一次给全，其余几项取主机此刻存着的值，不用快照里可能过时的。 */
export async function saveSeedLimit(host: PageHost, taskId: string, id: SeedLimitId, value: number): Promise<void> {
  const { hostId } = host;
  // 两次请求之间当前主机可能已经换掉，都发给任务所在的那台。
  const calls = host.rpc.daemon.task;
  const shown = host.data.peekTask(taskId);
  // `persisted`：读库里的值；不认识它的旧主机仍回快照里的，由已保存的值补上。
  const query = { taskId, persisted: true };
  const stored = await calls.get(query);
  await calls.setSeedLimits({
    taskId,
    ...seedLimitsOf(hostId, taskId, stored),
    uploadLimitBps: Math.max(0, stored.seedUploadLimitBps ?? 0),
    [id]: value,
  });
  const stale = rawLimits(shown ?? stored)[id];
  const others = saved().filter((item) => item.hostId !== hostId || item.taskId !== taskId || item.id !== id);
  saved.set(value === stale ? others : [...others, { hostId, taskId, id, stale, value }]);
}
