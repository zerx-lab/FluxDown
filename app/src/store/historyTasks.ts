// 历史列表的原料：每个任务一格，随任务表更新；同时维护各状态的任务数与任务组汇总。
import type { DownloadTaskView, GroupTally, RowKey } from "../shared/downloads";
import { localKey } from "../shared/downloads";
import type { TaskDto } from "../shared/protocol";
import { taskById } from "../shared/reducer";
import type { Tallied } from "./downloadOptions";
import type { Bucket } from "./historyBucket";
import type { Facts, TaskFacts } from "./historyFacts";
import { factsOfRemote, factsOfTask, sameFacts } from "./historyFacts";
import type { Steps } from "./slices";

/** 每步处理的任务数。 */
export const STEP = 64;

/** 一行与它所在的位置。`placed` 是它排进去时的字段，之后变化的在 `facts`。 */
export interface Slot<F extends Facts = Facts> {
  facts: F;
  placed: Facts | null;
  bucket: Bucket | null;
}

interface Group {
  readonly tally: GroupTally;
  readonly members: Set<Slot<TaskFacts>>;
}

export class HistoryTasks {
  /** 各状态的任务数，不受筛选影响。 */
  readonly counts: Record<Tallied, number> = {
    downloading: 0,
    pending: 0,
    paused: 0,
    completed: 0,
    failed: 0,
    seeding: 0,
  };
  readonly slots = new Map<RowKey, Slot<TaskFacts>>();
  /** 读入后还没有放好的任务与任务组。 */
  readonly changed = new Set<Slot<TaskFacts>>();
  readonly regroup = new Set<string>();
  /** 已经读入的任务表。 */
  tasks: readonly TaskDto[] = [];

  private readonly groups = new Map<string, Group>();
  private remote: readonly DownloadTaskView[] = [];
  private panel: readonly string[] = [];
  private inPanel: ReadonlySet<string> = new Set();

  tally(groupId: string): GroupTally | undefined {
    return this.groups.get(groupId)?.tally;
  }

  members(groupId: string): Iterable<Slot<TaskFacts>> {
    return this.groups.get(groupId)?.members ?? [];
  }

  /** 正在传输面板里显示。 */
  shownInPanel(taskId: string): boolean {
    return this.inPanel.has(taskId);
  }

  /** 读入 `touched`，`null` 为全部。没有变过的任务跳过，中途放弃后重来不会从头算起。 */
  *read(tasks: readonly TaskDto[], touched: ReadonlySet<string> | null): Steps {
    let step = 0;
    if (touched !== null) {
      for (const id of touched) {
        const task = taskById(tasks, id);
        if (task !== undefined) this.put(task);
        else this.drop(this.slots.get(localKey(id)));
        if (++step % STEP === 0) yield;
      }
    } else {
      // 从后往前：默认新的在前，读入时就大致有序。
      for (let at = tasks.length - 1; at >= 0; at -= 1) {
        this.put(tasks[at]);
        if (++step % STEP === 0) yield;
      }
      for (const slot of [...this.slots.values()]) {
        const { task } = slot.facts;
        if (task !== null && taskById(tasks, task.taskId) === undefined) this.drop(slot);
        if (++step % (STEP * 4) === 0) yield;
      }
    }
    this.tasks = tasks;
  }

  readRemote(remote: readonly DownloadTaskView[]): void {
    if (remote === this.remote) return;
    const keys = new Set(remote.map((view) => view.key));
    for (const { key } of this.remote) if (!keys.has(key)) this.drop(this.slots.get(key));
    for (const view of remote) {
      if (this.slots.get(view.key)?.facts.remote !== view) this.store(factsOfRemote(view));
    }
    this.remote = remote;
  }

  readPanel(panel: readonly string[]): void {
    if (panel === this.panel) return;
    const next = new Set(panel);
    for (const id of [...this.panel, ...panel]) {
      const slot = this.slots.get(localKey(id));
      if (slot !== undefined && next.has(id) !== this.inPanel.has(id)) this.changed.add(slot);
    }
    this.panel = panel;
    this.inPanel = next;
  }

  private put(task: TaskDto): void {
    if (this.slots.get(localKey(task.taskId))?.facts.task !== task) this.store(factsOfTask(task));
  }

  private store(facts: TaskFacts): void {
    const slot = this.slots.get(facts.key);
    if (slot === undefined) {
      const added: Slot<TaskFacts> = { facts, placed: null, bucket: null };
      this.slots.set(facts.key, added);
      this.tallyUp(added, 1);
      this.note(added);
      return;
    }
    const same = sameFacts(slot.facts, facts);
    if (!same) this.note(slot);
    this.tallyUp(slot, -1);
    // 列表的行就是这个对象。不用重排时就地换内容，否则旧任务会一直留在行里。
    if (same) Object.assign(slot.facts, facts);
    else slot.facts = facts;
    this.tallyUp(slot, 1);
    // 换了任务组时，新旧两组都要更新。
    if (!same) this.note(slot);
  }

  private drop(slot: Slot<TaskFacts> | undefined): void {
    if (slot === undefined) return;
    this.slots.delete(slot.facts.key);
    this.note(slot);
    this.tallyUp(slot, -1);
  }

  private note(slot: Slot<TaskFacts>): void {
    this.changed.add(slot);
    if (slot.facts.groupId !== "") this.regroup.add(slot.facts.groupId);
  }

  private tallyUp(slot: Slot<TaskFacts>, delta: 1 | -1): void {
    const { state, preparing, seeding, groupId, downloadedBytes, sizeBytes } = slot.facts;
    this.counts[state] += delta;
    if (seeding) this.counts.seeding += delta;
    if (groupId === "") return;
    let group = this.groups.get(groupId);
    if (group === undefined) {
      const none = { total: 0, completed: 0, failed: 0, downloading: 0, pending: 0, paused: 0 };
      group = { tally: { ...none, downloaded: 0, totalBytes: 0, speed: 0 }, members: new Set() };
      this.groups.set(groupId, group);
    }
    const { tally, members } = group;
    if (delta === 1) members.add(slot);
    else members.delete(slot);
    tally.total += delta;
    // 准备中的已经占用下载名额，算作下载中。
    tally[state === "pending" && preparing ? "downloading" : state] += delta;
    tally.downloaded += delta * downloadedBytes;
    tally.totalBytes += delta * sizeBytes;
    if (tally.total === 0) this.groups.delete(groupId);
  }
}
