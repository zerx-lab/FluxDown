// 队列的纯规则：内置队列、排期的时刻与星期、等待顺序。判定与引擎 `download_manager/queues.rs` 一致。
import type { QueueDto, QueuePositionDto, TaskDto } from "../../shared/protocol";
import { LATER_QUEUE_ID, MAIN_QUEUE_ID, TASK_STATUS } from "../../shared/protocol";

export const isMain = (queueId: string): boolean => queueId === MAIN_QUEUE_ID;

/** 内置队列不能改名、不能删除。 */
export const isBuiltin = (queueId: string): boolean => isMain(queueId) || queueId === LATER_QUEUE_ID;

/** 任务没有写队列时属于主队列。 */
export const queueOf = (task: Pick<TaskDto, "queueId">): string => task.queueId || MAIN_QUEUE_ID;

export const byPosition = (queues: readonly QueueDto[]): QueueDto[] => [...queues].sort((a, b) => a.position - b.position);

// —— 时刻 ——

/** `HH:MM` -> 当日分钟数；空或非法为 `null`，表示不定时。 */
export function parseTime(text: string): number | null {
  const match = /^(\d{1,2}):(\d{1,2})$/.exec(text.trim());
  if (match === null) return null;
  const hours = Number(match[1]);
  const minutes = Number(match[2]);
  return hours < 24 && minutes < 60 ? hours * 60 + minutes : null;
}

// —— 星期 ——

export const EVERY_DAY = 0b1111111;

/** 协议里 0 等同每天；第 0 位是周一。 */
export const daysOf = (mask: number): number => mask & EVERY_DAY || EVERY_DAY;

export const hasDay = (mask: number, day: number): boolean => (daysOf(mask) & (1 << day)) !== 0;

/** 相邻的日子合成一段，如周一到周五是 `[0, 4]`；不跨周。 */
export function dayRuns(mask: number): [first: number, last: number][] {
  const runs: [number, number][] = [];
  for (let day = 0; day < 7; day += 1) {
    if (!hasDay(mask, day)) continue;
    const run = runs.at(-1);
    if (run !== undefined && run[1] === day - 1) run[1] = day;
    else runs.push([day, day]);
  }
  return runs;
}

// —— 排期 ——

export type Schedule = Pick<QueueDto, "scheduleEnabled" | "scheduleStart" | "scheduleStop" | "scheduleDays">;

export const isScheduleEmpty = (schedule: Schedule): boolean => schedule.scheduleStart === "" && schedule.scheduleStop === "";

/** 草稿与主机上的不同；两边都没有时刻时没有可保存的内容，算相同。 */
export function scheduleChanged(draft: Schedule, stored: Schedule): boolean {
  if (isScheduleEmpty(draft) && isScheduleEmpty(stored)) return false;
  return (
    draft.scheduleEnabled !== stored.scheduleEnabled ||
    draft.scheduleStart !== stored.scheduleStart ||
    draft.scheduleStop !== stored.scheduleStop ||
    daysOf(draft.scheduleDays) !== daysOf(stored.scheduleDays)
  );
}

/** 停止早于启动：23:00 启动、次日 07:00 停止。 */
export function crossesMidnight(schedule: Schedule): boolean {
  const start = parseTime(schedule.scheduleStart);
  const stop = parseTime(schedule.scheduleStop);
  return start !== null && stop !== null && stop < start;
}

/**
 * 跨午夜的排期里，启动次日没有选中：引擎在每个时刻都看当天是否选中，那天的停止不会执行，
 * 要等到下一个选中的日子。返回第一个这样的启动日与真正停止的日子；没有则为 `null`。
 */
export function overrun(schedule: Schedule): { start: number; stop: number } | null {
  if (!crossesMidnight(schedule)) return null;
  for (let day = 0; day < 7; day += 1) {
    if (!hasDay(schedule.scheduleDays, day) || hasDay(schedule.scheduleDays, (day + 1) % 7)) continue;
    let stop = (day + 1) % 7;
    while (!hasDay(schedule.scheduleDays, stop)) stop = (stop + 1) % 7;
    return { start: day, stop };
  }
  return null;
}

// —— 任务 ——

/** 主机已经收到、还没有推送回来的顺序号。 */
export interface PendingOrder {
  /** 提交时主机上的顺序号；它变了说明已经推送，这一条作废。 */
  before: number;
  order: number;
  /** 用户排的顺序；否则是移入队列时排到了末尾。 */
  manual: boolean;
}

/** 键见 `orderKey`。 */
export type PendingOrders = ReadonlyMap<string, PendingOrder>;

export const orderKey = (queueId: string, taskId: string): string => `${queueId}/${taskId}`;

const pendingOf = (task: TaskDto, queueId: string, pending: PendingOrders): PendingOrder | undefined => {
  const entry = pending.get(orderKey(queueId, task.taskId));
  return entry?.before === task.queueOrder ? entry : undefined;
};

/** 队列里最大的顺序号。移入的任务由主机接在它后面。 */
export function lastOrder(tasks: readonly TaskDto[], queueId: string, pending: PendingOrders): number {
  let last = 0;
  for (const task of tasks) {
    if (queueOf(task) === queueId) last = Math.max(last, pendingOf(task, queueId, pending)?.order ?? task.queueOrder);
  }
  return last;
}

/**
 * 队列里等待下载的任务，先开始的在前；`startable` 是这个队列等待中与已暂停的任务。
 * 运行中的队列是正在排队的任务，按引擎的排队次序；停止的队列是启动时会开始的任务（含已暂停的），
 * 按保存的顺序，与 `queue_startable_task_ids` 相同。刚排过的顺序主机不推送，先按提交的显示。
 */
export function waitingTasks(
  startable: readonly TaskDto[],
  queue: Pick<QueueDto, "queueId" | "isRunning">,
  positions: readonly QueuePositionDto[],
  pending: PendingOrders,
): TaskDto[] {
  const waiting = startable.filter((task) => !queue.isRunning || task.status === TASK_STATUS.pending);
  if (waiting.length < 2) return waiting;
  const orders = new Map<string, number>();
  let sorted = false;
  for (const task of waiting) {
    const entry = pendingOf(task, queue.queueId, pending);
    orders.set(task.taskId, entry?.order ?? task.queueOrder);
    if (entry !== undefined && entry.manual && entry.order !== entry.before) sorted = true;
  }
  const places = new Map<string, number>();
  if (queue.isRunning && !sorted) for (const { taskId, order } of positions) places.set(taskId, order);
  const place = (task: TaskDto) => places.get(task.taskId) ?? Number.MAX_SAFE_INTEGER;
  const order = (task: TaskDto) => orders.get(task.taskId) ?? 0;
  return waiting.sort(
    (a, b) =>
      place(a) - place(b) ||
      order(a) - order(b) ||
      Number(a.createdAt) - Number(b.createdAt) ||
      (a.taskId < b.taskId ? -1 : 1),
  );
}
