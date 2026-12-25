// 重新同步时把新到的表并进手上的旧表：内容相同的任务沿用旧对象，只应用变过、新增与消失的。
// 新旧两份因此不会同时留在内存里，界面也只动变过的行。
import type { DaemonSnapshot, QueuePositionDto, TaskDto } from "../shared/protocol";
import { applyDaemonEvents, normalizeTask, taskById } from "../shared/reducer";
import { sameData } from "./sameData";

/** 变过的任务攒够这么多就先应用：全都变过时，旧的那份也随收随放。 */
const MANY_REPLACED = 512;

export class TableReload {
  private readonly taskTotal: number;
  private readonly queueTotal: number;
  /** 已收到的全部任务，用来找出消失的。 */
  private readonly ids: string[] = [];
  private readonly queuePositions: QueuePositionDto[] = [];
  /** 变过与新增的任务里还没有应用的。 */
  private changed: TaskDto[] = [];
  /** `changed` 里旧表也有的任务数。 */
  private replaced = 0;

  constructor(taskTotal: number, queueTotal: number) {
    this.taskTotal = taskTotal;
    this.queueTotal = queueTotal;
  }

  /** 两张表都收满了。 */
  get complete(): boolean {
    return this.ids.length >= this.taskTotal && this.queuePositions.length >= this.queueTotal;
  }

  /** 收下一页，返回并入后的状态。`daemon` 里是手上的表；收满之前通常原样返回。 */
  add(daemon: DaemonSnapshot, tasks: readonly TaskDto[], queuePositions: readonly QueuePositionDto[]): DaemonSnapshot {
    for (const item of tasks) {
      const task = normalizeTask(item);
      const known = taskById(daemon.tasks, task.taskId);
      this.ids.push((known ?? task).taskId);
      if (known !== undefined) {
        if (sameData(known, task)) continue;
        this.replaced += 1;
      }
      this.changed.push(task);
    }
    for (const position of queuePositions) {
      const known = daemon.queuePositions[this.queuePositions.length];
      this.queuePositions.push(sameData(known, position) ? known : position);
    }
    if (this.complete) return this.finish(daemon);
    return this.replaced < MANY_REPLACED ? daemon : this.applyChanged(daemon);
  }

  private applyChanged(daemon: DaemonSnapshot): DaemonSnapshot {
    const data = this.changed;
    this.changed = [];
    this.replaced = 0;
    if (data.length === 0) return daemon;
    // 第一次载入没有旧表，直接用收到的这一份。
    if (daemon.tasks.length === 0) return { ...daemon, tasks: data };
    return applyDaemonEvents(daemon, [{ type: "tasksChanged", data }]);
  }

  private finish(daemon: DaemonSnapshot): DaemonSnapshot {
    const { taskTotal, queueTotal, ...merged } = this.dropMissing(this.applyChanged(daemon));
    const { queuePositions } = this;
    const moved =
      queuePositions.length !== merged.queuePositions.length ||
      queuePositions.some((position, at) => position !== merged.queuePositions[at]);
    return moved ? { ...merged, queuePositions } : merged;
  }

  /** 收到的都已并入，此时多出来的就是主机上已经没有的。 */
  private dropMissing(daemon: DaemonSnapshot): DaemonSnapshot {
    if (daemon.tasks.length === this.ids.length) return daemon;
    const present = new Set(this.ids);
    const taskIds = daemon.tasks.map(({ taskId }) => taskId).filter((taskId) => !present.has(taskId));
    return applyDaemonEvents(daemon, [{ type: "tasksDeleted", data: { taskIds } }]);
  }
}
