// 各队列的任务数，以及可以开始的任务。第一次读时扫一遍任务表，之后只看变过的任务。
import { signal } from "nsh";
import type { TaskDto } from "../shared/protocol";
import { MAIN_QUEUE_ID, TASK_STATUS } from "../shared/protocol";
import { taskById } from "../shared/reducer";
import { KeyedSignal } from "./keyedSignal";
import { sameData } from "./sameData";

export interface QueueCount {
  readonly total: number;
  /** 已完成以外的任务，含失败的。 */
  readonly unfinished: number;
}

interface Queue {
  total: number;
  unfinished: number;
  readonly startable: Map<string, TaskDto>;
  /** `startable` 最近一次变化的序号；没有变过为 0。 */
  version: number;
  /** 按当前 `startable` 列出的一份；变过以后为 `null`，有人读时再列。 */
  listed: readonly TaskDto[] | null;
}

const NO_TASKS: readonly TaskDto[] = [];

const isStartable = ({ status }: TaskDto): boolean => status === TASK_STATUS.pending || status === TASK_STATUS.paused;

export class QueueIndex {
  private tasks: readonly TaskDto[] = NO_TASKS;
  /** `null` = 还没有人读过，或整表换过，下次读时重新扫。 */
  private queues: Map<string, Queue> | null = null;
  /** 变化的序号，只增不减：重新扫过以后也不会与以前的相同。 */
  private changes = 0;

  private readonly counts = new KeyedSignal<string, QueueCount>((queueId) => {
    const { total, unfinished } = this.indexed().get(queueId) ?? { total: 0, unfinished: 0 };
    return { total, unfinished };
  }, sameData);
  private readonly versions = new KeyedSignal<string, number>((queueId) => this.indexed().get(queueId)?.version ?? 0);
  /** 任何一个队列的 `startable` 变过。 */
  private readonly anyVersion = signal(0);

  /** 队列的任务数；只在数目变化时更新。 */
  count(queueId: string): QueueCount {
    return this.counts.read(queueId);
  }

  /** 队列里等待中与已暂停的任务，次序不定；只在它们变化时更新。 */
  startable(queueId: string): readonly TaskDto[] {
    this.versions.read(queueId);
    const queue = this.indexed().get(queueId);
    return queue === undefined ? NO_TASKS : (queue.listed ??= [...queue.startable.values()]);
  }

  /** 全部队列里有没有符合 `test` 的等待中或已暂停的任务；只在这些任务变化时更新。 */
  someStartable(test: (task: TaskDto) => boolean): boolean {
    this.anyVersion();
    for (const { startable } of this.indexed().values()) {
      for (const task of startable.values()) if (test(task)) return true;
    }
    return false;
  }

  /** `touched` 是变过的任务；`null` = 整表换过。 */
  update(tasks: readonly TaskDto[], touched: ReadonlySet<string> | null): void {
    const before = this.tasks;
    this.tasks = tasks;
    if (this.queues === null || tasks === before) return;
    if (touched === null) {
      this.queues = null;
      this.counts.refresh(null);
      this.versions.refresh(null);
      this.changes += 1;
      this.anyVersion.set(this.changes);
      return;
    }
    const { changes } = this;
    const changed = new Set<string>();
    for (const taskId of touched) {
      const left = taskById(before, taskId);
      const right = taskById(tasks, taskId);
      if (left !== undefined) changed.add(this.tally(this.queues, left, -1));
      if (right !== undefined) changed.add(this.tally(this.queues, right, 1));
    }
    this.counts.refresh(changed);
    this.versions.refresh(changed);
    if (this.changes !== changes) this.anyVersion.set(this.changes);
  }

  private indexed(): Map<string, Queue> {
    if (this.queues === null) {
      this.queues = new Map();
      for (const task of this.tasks) this.tally(this.queues, task, 1);
    }
    return this.queues;
  }

  /** 计入或去掉一个任务，返回它所在的队列。 */
  private tally(queues: Map<string, Queue>, task: TaskDto, delta: 1 | -1): string {
    // 没有写队列的任务属于主队列。
    const queueId = task.queueId || MAIN_QUEUE_ID;
    let queue = queues.get(queueId);
    if (queue === undefined) {
      queue = { total: 0, unfinished: 0, startable: new Map(), version: 0, listed: null };
      queues.set(queueId, queue);
    }
    queue.total += delta;
    if (task.status !== TASK_STATUS.completed) queue.unfinished += delta;
    if (isStartable(task)) {
      if (delta === 1) queue.startable.set(task.taskId, task);
      else queue.startable.delete(task.taskId);
      this.changes += 1;
      queue.version = this.changes;
      queue.listed = null;
    }
    return queueId;
  }
}
