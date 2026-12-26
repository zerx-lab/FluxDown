// 进度里的失败只作待定：主机要么在等自动重试，要么放弃并发来状态为失败的任务行，后者才算失败；
// 两端外壳照同一条规则发通知。等待期间算「准备中」，原因留在 `errorMessage`，重新开始时主机会清掉它。
import type { AgentEvent, TaskDto } from "../shared/protocol";
import { TASK_STATUS } from "../shared/protocol";
import { taskById } from "../shared/reducer";

type Row = Pick<TaskDto, "status" | "errorMessage">;

const waits = (row: Row | undefined): boolean => row?.status === TASK_STATUS.preparing && row.errorMessage !== "";

/**
 * 按先后过一遍一批事件，分出等重试与真失败。任务行与进度各走一路，任务行可能先到，同一批里也一样，
 * 所以要知道每个任务处理到此刻的状态。
 */
export class Verdicts {
  /** 这一批里已经变过的任务；其余的问 `find`。 */
  private readonly rows = new Map<string, Row>();
  private find: (taskId: string) => Row | undefined;
  private retrying: number;

  /** `find` 查这一批之前的任务；`retrying` 是主机上在等自动重试的任务数。 */
  constructor(find: (taskId: string) => Row | undefined, retrying: number) {
    this.find = find;
    this.retrying = retrying;
  }

  judge(event: AgentEvent): AgentEvent {
    if (event.type !== "daemon") return event;
    const change = event.data;
    switch (change.type) {
      case "taskChanged":
        this.rows.set(change.data.taskId, change.data);
        return event;
      case "tasksChanged":
        for (const row of change.data) this.rows.set(row.taskId, row);
        return event;
      case "runtimeStatsChanged":
        this.retrying = change.data.retryPendingTasks ?? 0;
        return event;
      case "engine":
        break;
      default:
        return event;
    }
    const message = change.data;
    if (message.type === "tasksSnapshot") {
      const tasks = this.keepWaiting(message.tasks);
      return tasks === message.tasks ? event : { ...event, data: { ...change, data: { ...message, tasks } } };
    }
    if (message.type !== "taskProgress") return event;
    const { taskId, errorMessage } = message;
    // 带 `deleted` 的是删除，不是失败；任务行已经说失败的，迟到的进度不改它。
    const pending =
      message.status === TASK_STATUS.error && errorMessage !== "deleted" && this.now(taskId)?.status !== TASK_STATUS.error;
    const status = pending ? TASK_STATUS.preparing : message.status;
    this.rows.set(taskId, { status, errorMessage });
    return pending ? { ...event, data: { ...change, data: { ...message, status } } } : event;
  }

  private now(taskId: string): Row | undefined {
    return this.rows.get(taskId) ?? this.find(taskId);
  }

  /** 整表里等重试的任务也写着失败；原本在等的继续等，直到主机单独发来它的任务行。原因被清空的是换了链接，主机不再重试它。 */
  private keepWaiting(tasks: TaskDto[]): TaskDto[] {
    const waiting = (task: TaskDto) => task.status === TASK_STATUS.error && task.errorMessage !== "" && waits(this.now(task.taskId));
    const kept =
      this.retrying > 0 && tasks.some(waiting)
        ? tasks.map((task) => (waiting(task) ? { ...task, status: TASK_STATUS.preparing } : task))
        : tasks;
    this.rows.clear();
    this.find = (taskId) => taskById(kept, taskId);
    return kept;
  }
}
